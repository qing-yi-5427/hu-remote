"""Offline regression checks. No device or external process is required."""

import itertools
import unittest
from unittest.mock import patch

if __package__:
    from . import surface_rate as rate
else:
    import surface_rate as rate


def times(gaps):
    return list(itertools.accumulate(gaps, initial=8_000_000_000_000_001))


class SurfaceRateTest(unittest.TestCase):
    def test_parses_period_and_filters_invalid_or_duplicate_presentations(self):
        text = "16666667\n1 37 3\n1 37 4\n0 0 0\n0 9223372036854775807 0\n0 59 2"
        self.assertEqual(rate.parse_sample(text), (16_666_667, {37, 59}))
        self.assertEqual(rate.parse_sample("1 37 3\n0 59 2"), (None, {37, 59}))
        for header in ("0", "-1", "9223372036854775807", "invalid"):
            self.assertIsNone(rate.parse_sample(header)[0])

    def test_exact_and_fractional_thresholds(self):
        for period in (16_666_666, 16_666_667):
            edges = [(n * period + 1) // 2 for n in (3, 5, 7)]
            gaps = [v for edge in edges for v in (edge - 1, edge)]
            result = rate.summarize(times(gaps), [period])
            self.assertEqual([result[k] for k in ("ge1_5T", "ge2_5T", "ge3_5T")], [5, 3, 1])
            self.assertNotIn("buckets", result)

    def test_old_fields_and_nearest_rank(self):
        stamps = times([16_000_000] * 95 + [32_000_000] * 3 + [50_000_000, 50_000_001])
        result = rate.summarize(stamps[::-1] + stamps, [16_000_000, 16_000_001])
        self.assertEqual(result, dict(seconds=1.716, intervals=100, fps=58.28,
                                     medianMs=16.0, p95Ms=16.0, over50ms=1,
                                     p99Ms=50.0, maxMs=50.0, refreshPeriodNs=16_000_000,
                                     refreshHz=62.5, ge1_5T=5, ge2_5T=2, ge3_5T=0))

    def test_unavailable_or_variable_refresh_still_reports_absolute_times(self):
        for periods in ([], [None], [16_666_666, None], [16_666_666, 8_333_333]):
            stats = rate.summarize(times([10_000_000, 52_000_000]), periods, True)
            self.assertEqual(stats["maxMs"], 52)
            self.assertEqual(stats["over50ms"], 1)
            self.assertIsNone(stats["refreshHz"])
            self.assertIsNone(stats["ge1_5T"])
            self.assertIsNone(stats["buckets"][0]["ge2_5T"])

    def test_windows_include_boundary_empty_and_partial_spans(self):
        stamps = times([10 * rate.SECOND, 11 * rate.SECOND, rate.SECOND])
        stats = rate.summarize(stamps, [16_666_667], True)
        windows = stats["buckets"]
        self.assertEqual([w["startSeconds"] for w in windows], [0, 10, 20])
        self.assertEqual([w["intervals"] for w in windows], [1, 0, 2])
        self.assertEqual([w["fps"] for w in windows], [.1, 0, 1.0])
        self.assertIsNone(windows[1]["p95Ms"])
        self.assertEqual(windows[2]["seconds"], 2)
        for k in ("intervals", "over50ms", "ge1_5T", "ge2_5T", "ge3_5T"):
            self.assertEqual(sum(w[k] for w in windows), stats[k])

    def test_no_additional_polling(self):
        rows = "\n".join(f"0 {n * 10_000_000 + 1} 0" for n in range(101))
        responses = ["layer", "10000000\n0 1 0", "10000000\n" + rows]
        with patch.object(rate.subprocess, "check_output", side_effect=responses) as shell, \
             patch.object(rate.time, "monotonic", side_effect=[0, 0, 1, 1]), \
             patch.object(rate.time, "sleep"):
            result = rate.measure("fake", "layer", 1, True)
        self.assertEqual(shell.call_count, 3)
        self.assertEqual(result["fps"], 100)
        self.assertEqual(result["buckets"][0]["intervals"], 100)


if __name__ == "__main__":
    unittest.main()
