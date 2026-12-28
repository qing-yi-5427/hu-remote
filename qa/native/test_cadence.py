import json
import tempfile
import unittest
from pathlib import Path

from cadence import echo, fit, gaps, nearest_deltas, prefix


class Cadence(unittest.TestCase):
    def test_fit_keeps_skips_and_short_bursts(self):
        times = [3 + i * 524.288 for i in (0, 1, 2, 4, 5, 6, 8)]
        estimate = fit(times)
        self.assertAlmostEqual(estimate["period_ms"], 524.288)
        self.assertEqual(estimate["abs_residual_ms"]["max"], 0)
        self.assertEqual(estimate["two_cycles"], 2)
        times.insert(1, 5)
        self.assertEqual(fit(times)["other"], 1)
        self.assertIsNone(fit([0, 10, 20, 30]))
        with self.assertRaises(ValueError):
            fit(times[::-1])

    def test_long_gap_preserves_next_and_final_interval(self):
        report, ends = gaps([9, 59, 115, 116, 220], 50)
        self.assertEqual(ends, [115, 220])
        self.assertEqual(report["followed_within_5ms"], 1)
        self.assertEqual(report["interval_ms"]["n"], 4)
        self.assertEqual(report["long_gap_ms"]["n"], 2)
        self.assertIsNone(nearest_deltas([], ends))
        self.assertEqual(nearest_deltas(ends, [122, 218])["signed_ms"]["min"], -7)
        self.assertEqual(nearest_deltas(ends, [122, 218])["signed_ms"]["max"], 2)

    def test_audio_references_use_authenticated_arrivals_not_callback_time(self):
        def row(kind, t, reference=0):
            return {
                "kind": kind,
                "at_us": t * 1000,
                "revision": 1,
                "reference_us": reference * 1000,
            }

        data = [
            row("V", 0),
            row("R", 10),
            row("R", 20),
            row("A", 55, 0),
            row("A", 56, 51),
            row("V", 59),
        ]
        result = prefix(data)
        self.assertEqual(result["audio_arrival"]["long_gaps"], 1)
        self.assertEqual(result["device_render"]["long_gaps"], 0)
        self.assertEqual(result["video_minus_nearest_audio_gap_end"]["signed_ms"]["p50"], 8)
        data[-1]["revision"] = 2
        with self.assertRaises(ValueError):
            prefix(data)

    def test_echo_timeout_is_not_a_zero_roundtrip(self):
        samples = [{"end_ms": i * 900, "rtt_ms": v} for i, v in enumerate((10, 68, None, 6))]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "rows.json"
            path.write_text(json.dumps(samples), encoding="utf8")
            measured = echo(path)
        self.assertEqual(measured["failed"], 1)
        self.assertEqual(measured["rtt_ms"]["min"], 6)
        self.assertEqual(measured["over_35_ms"], 1)


if __name__ == "__main__":
    unittest.main()
