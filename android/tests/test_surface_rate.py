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

    def test_optional_gaps_use_relative_starts_and_unrounded_thresholds(self):
        marks = times([50_000_000, 90_000_000, 10_000_000, 90_000_001, 100_000_000, 100_000_001])
        report = rate.summarize(marks[::-1] + marks, [], long_gaps=True)
        self.assertEqual((report["over50ms"], report["over90ms"], report["over100ms"]), (4, 3, 1))
        self.assertEqual([r["startMs"] for r in report["longGaps"]], [50, 150, 240, 340])
        self.assertEqual(report["medianLongGapSpacingMs"], 100)
        self.assertIsNone(report["refreshHz"])
        for gap in (50_000_000, 50_000_001):
            one = rate.summarize(times([gap, 10_000_000]), [16_666_667], long_gaps=True)
            self.assertEqual(len(one["longGaps"]), int(gap > 50_000_000))
            self.assertIsNone(one["medianLongGapSpacingMs"])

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
        self.assertNotIn("pollTimeouts", result)

    def test_one_timeout_retries_same_layer_without_partial_output_or_another_sleep(self):
        partial = rate.subprocess.TimeoutExpired("fake", .75, output=b"10000000\n0 12345 0\n")
        rows = "\n".join(f"0 {n * 16_666_667 + 1} 0" for n in range(91))
        responses = ["layer", "16666667\n0 1 0", partial, "16666667\n" + rows]
        with patch.object(rate.subprocess, "check_output", side_effect=responses) as shell, \
                patch.object(rate.time, "monotonic", side_effect=[0, 0, 1.5, 1.5]), \
                patch.object(rate.time, "sleep") as sleep:
            result = rate.measure("fake", "layer", 1, True)
        sleep.assert_called_once_with(.45)
        self.assertEqual(shell.call_args_list[2], shell.call_args_list[3])
        self.assertEqual(result["pollTimeouts"], 1)
        self.assertEqual(result["intervals"], 90)
        self.assertEqual(result["buckets"][0]["intervals"], 90)
        self.assertEqual(result["refreshPeriodNs"], 16_666_667)

    def test_retry_deadlines_fit_high_refresh_history(self):
        for hz in (60, 120, 144):
            period = round(rate.SECOND / hz)
            responses = ["layer", f"{period}\n0 1 0", rate.subprocess.TimeoutExpired("fake", .1),
                         rate.subprocess.TimeoutExpired("fake", .1)]
            with self.subTest(hz=hz), patch.object(rate.subprocess, "check_output", side_effect=responses) as shell, \
                    patch.object(rate.time, "sleep") as sleep, self.assertRaises(rate.subprocess.TimeoutExpired):
                rate.measure("fake", "layer", 1)
            self.assertEqual(shell.call_count, 4)
            deadlines = [c.kwargs["timeout"] for c in shell.call_args_list]
            self.assertEqual(deadlines[:2], [5, 5])
            self.assertTrue(all(0 < deadline <= .75 for deadline in deadlines[2:]))
            self.assertLess(sleep.call_args.args[0] + sum(deadlines[2:]), 127 * period / rate.SECOND)

    def test_retry_must_overlap_last_complete_snapshot_and_cover_elapsed_time(self):
        for recovered, reason in [("", "lost frame history"),
                                  ("0 12345 0\n0 1000000001 0", "lost frame history"),
                                  ("0 1 0\n0 2 0\n0 3 0", "motion did not cover")]:
            # A partial response must not bridge a gap between complete snapshots.
            timeout = rate.subprocess.TimeoutExpired("fake", .75, output=b"16666667\n0 1 0\n0 12345 0")
            responses = ["layer", "16666667\n0 1 0", timeout, "16666667\n" + recovered]
            with self.subTest(recovered=recovered), \
                    patch.object(rate.subprocess, "check_output", side_effect=responses), \
                    patch.object(rate.time, "monotonic", side_effect=[0, 0, 1, 1]), \
                    patch.object(rate.time, "sleep"), self.assertRaisesRegex(RuntimeError, reason):
                rate.measure("fake", "layer", 1)

    def test_no_retry_before_establishing_the_baseline(self):
        with patch.object(rate.subprocess, "check_output",
                          side_effect=["layer", rate.subprocess.TimeoutExpired("fake", 5)]) as shell, \
                self.assertRaises(rate.subprocess.TimeoutExpired):
            rate.measure("fake", "layer", 1)
        self.assertEqual(shell.call_count, 2)


if __name__ == "__main__":
    unittest.main()
