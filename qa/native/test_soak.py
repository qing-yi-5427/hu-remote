import unittest

from soak import audio_windows, changes, windows


class Soak(unittest.TestCase):
    def test_excludes_overlapping_intervals_and_marks_missing_data_unknown(self):
        rows = [{"sampled_ns": t, "handles": t} for t in (0, 2, 3, 5, 6, 7)]
        summary = windows(rows, 1, 5)
        self.assertEqual(summary["samples"], 2)
        self.assertEqual(summary["metrics"]["handles"]["min"], 3)
        self.assertEqual(summary["metrics"]["handles"]["max"], 5)
        self.assertIsNone(summary["metrics"]["vram_mib"])
        self.assertIsNone(summary["change_start_s"])
        with self.assertRaises(ValueError):
            windows(rows[::-1], 1, 5)

    def test_change_uses_two_complete_minutes_after_warmup(self):
        raw = [{"sampled_ns": t * 1_000_000_000, "private_mib": 5 + t // 60} for t in range(195)]
        summary = windows(raw, 0, 194_000_000_000)
        self.assertEqual(summary["change_start_s"], [60, 120])
        self.assertEqual(summary["change_full_minutes"], {"private_mib": 1})
        self.assertEqual(summary["minutes"][-1]["span_s"], 14.0)

    def test_underflows_then_counter_reset_are_both_reported(self):
        data = [{"t": i, "audio": {"underflows": n}} for i, n in enumerate([0, 0, 2, 2, 0])]
        self.assertEqual(
            changes(data, "audio", ["underflows"]),
            [{"t_ms": 2, "underflows": 2}, {"t_ms": 4, "underflows": 0}],
        )

    def test_audio_bins_separate_missing_correlations_and_exclude_cleanup(self):
        frames = [
            {"t": 0, "audio": {"decoded": 0, "queue": 0}},
            {"t": 123, "audio": {"decoded": 1, "queue": 480, "reserve": 2880, "skew_us": None}},
            {"t": 177000, "audio": {"decoded": 234, "queue": 1440, "skew_us": -75000}},
            {"t": 180000, "audio": {"decoded": 235, "queue": 2400}},
            {"t": 181000, "audio": {"decoded": 236, "queue": 4800, "skew_us": 100}},
        ]
        first, partial = audio_windows(frames, 181)
        self.assertEqual(first["queue_ms"]["mean"], 20.0)
        self.assertEqual(first["reserve_ms"]["p50"], 60.0)
        self.assertEqual(first["av_clock_ms"]["n"], 1)
        self.assertEqual(first["av_clock_ms"]["p50"], -75.0)
        self.assertEqual(partial["audio_samples"], 1)
        self.assertEqual(partial["queue_ms"]["mean"], 50.0)
        self.assertIsNone(partial["av_clock_ms"])
        self.assertIsNone(partial["reserve_ms"])
