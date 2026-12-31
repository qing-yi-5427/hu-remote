import json
import unittest

from startup import startup, summarize


class StartupTests(unittest.TestCase):
    def test_old_partial_cold_starts_keep_unknown_durations(self):
        report = startup([
            ["socket-worker", 0.01], ["cuda-context", 810.01], ["display-color", 812],
            ["dcomp-target", 813], ["d3d-device", 1478], ["parser", 1673],
        ])
        self.assertEqual(report["broad_durations_ms"]["cuda-context"], 810)
        self.assertEqual(report["broad_durations_ms"]["d3d-device"], 665)
        self.assertEqual(report["parser_ready_ms"], 1673)
        self.assertIsNone(report["first_submit_ms"])
        self.assertIsNone(report["first_stage_ms"])
        self.assertIsNone(report["multiple_cuda_attempts"])

    def test_detailed_first_adapter_and_subsequent_attempts(self):
        points = list(zip([
            "socket-worker", "cuda-driver-table", "cuda-init", "cuda-device-count",
            "cuda-first-device", "cuda-first-context", "cuda-next-adapters",
            "cuda-context", "parser", "first-submit", "first-stage", "first-reply",
        ], [0, 4, 6, 9, 12, 15, 17, 187, 331, 359, 399, 402], strict=True))
        result = startup(points)
        self.assertTrue(result["multiple_cuda_attempts"])
        self.assertEqual(result["broad_durations_ms"]["cuda-context"], 187)
        self.assertEqual(result["consecutive_durations_ms"]["cuda-context"], 170)
        self.assertEqual(result["broad_durations_ms"]["first-stage"], 40)

    def test_active_only_batching_is_separate(self):
        result = summarize([json.dumps({
            "kind": "hevc-active", "decodeAheadBatchCountsForSizes1To4": [307, 88, 89, 99],
        })])
        self.assertFalse(result["startup"])
        self.assertEqual(result["batch_units"], [1146])

    def test_timeline_must_be_unique_finite_and_ordered(self):
        for phase, ms in [("socket-worker", 2), ("parser", 0), ("parser", float("inf")),
                          ("parser", True), ("unknown", 3)]:
            with self.assertRaises(ValueError):
                startup([["socket-worker", 1], [phase, ms]])
        with self.assertRaises(ValueError):
            summarize(['{"kind": "hevc-active"}'])


if __name__ == "__main__":
    unittest.main()
