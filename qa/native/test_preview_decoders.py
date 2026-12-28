"""Pure checks for the Windows delivery's module and engine evidence."""

import unittest

from preview_decoders import EXPECTED, assess
from preview_suite import MEDIA, validate_case


def evidence(case):
    nvdec = int(case in ("avc-4k", "avc-4k-virtual", "hevc-4k"))
    mf = int(case in ("avc-1080p", "avc-4k-driver-off"))
    rows = [
        {
            "processes": 1,
            "module_pids": 1,
            "elapsed_s": i / 2,
            "gpu_VideoDecode_pct": 1.75 if nvdec or mf else 0,
            "nvdec": nvdec,
            "mf_h264": mf,
            "web_runtime": 0,
            "native_aac": 1,
        }
        for i in range(1, 17)
    ]
    return rows, {
        "samples": 16,
        "complete": 16,
        "nvdec": 16 * nvdec,
        "web_runtime": 0,
        "native_aac": 16,
    }


class DecoderEvidence(unittest.TestCase):
    def test_every_hp_case_has_a_separate_hardware_policy(self):
        hp = {name for name, opts in MEDIA.items() if opts[0] in ("h264", "hevc")}
        self.assertEqual(set(EXPECTED), hp)
        for name in hp:
            with self.subTest(name=name):
                rows, runtime = evidence(name)
                report, errors = assess(name, rows, runtime)
                self.assertEqual(errors, [])
                self.assertEqual(report["samples"], 12)
                self.assertEqual(report["coverage_seconds"], 5.5)
                software = name == "hevc-4k-driver-off"
                self.assertEqual(report["video_decode_active"], 0 if software else 12)

    def test_unconditional_nvdec_request_is_still_enforced(self):
        rows, runtime = evidence("avc-1080p")
        self.assertFalse(assess("avc-1080p", rows, runtime)[1])
        report = validate_case(
            {"case": "avc-1080p", "runtime": runtime, "errors": []}, hp=True, expect_nvdec=True
        )
        self.assertIn("expected NVDEC module not observed", report["errors"])

    def test_job_coverage_cannot_be_replaced_by_activity_outside_the_app(self):
        for name in EXPECTED:
            for key, wrong in (
                ("processes", 2),
                ("module_pids", True),
                ("web_runtime", 1),
                ("native_aac", 0),
                ("elapsed_s", 2.0),
                ("gpu_VideoDecode_pct", None),
                ("gpu_VideoDecode_pct", float("nan")),
                ("gpu_VideoDecode_pct", float("inf")),
                ("gpu_VideoDecode_pct", False),
                ("gpu_VideoDecode_pct", -1),
                ("gpu_VideoDecode_pct", 0.1 if name == "hevc-4k-driver-off" else 0.0),
                ("mf_h264", None),
            ):
                with self.subTest(name=name, key=key, wrong=wrong):
                    rows, runtime = evidence(name)
                    rows[9].update(host_gpu_VideoDecode_pct=50, background_gpu_VideoDecode_pct=32)
                    rows[9][key] = wrong
                    self.assertTrue(assess(name, rows, runtime)[1])

    def test_matching_modules_must_be_observed_during_playback(self):
        for name in EXPECTED:
            rows, runtime = evidence(name)
            rows[9]["nvdec"] ^= 1
            runtime["nvdec"] = sum(r["nvdec"] for r in rows)
            self.assertTrue(assess(name, rows, runtime)[1])
        for name in ("avc-1080p", "avc-4k-driver-off"):
            rows, runtime = evidence(name)
            rows[7]["mf_h264"] = 0
            self.assertTrue(assess(name, rows, runtime)[1])

    def test_sparse_or_mismatched_resource_records_are_rejected(self):
        case = "avc-4k"
        rows, runtime = evidence(case)
        for selection in ([], rows[:-1], rows[::-1], rows + [rows[0]]):
            self.assertTrue(assess(case, selection, runtime)[1])
        self.assertTrue(assess(case, rows, dict(runtime, nvdec=0))[1])
        for i, row in enumerate(rows):
            row["elapsed_s"] = 2 + i / 10
        self.assertTrue(assess(case, rows, runtime)[1])


if __name__ == "__main__":
    unittest.main()
