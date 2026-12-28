import unittest

from lan_present import presentation
from submissions import inspect_rows, quantiles


class Measurements(unittest.TestCase):
    def test_sparse_landscape_preserves_redraws_and_unknown_loss(self):
        rows = [(10, 1, 2, 3, 4), (11, 1, 2, 3, 4), (64, 5, 2, 3, 6), (70, 1, 2, 3, 4)]
        r = presentation(rows, 1000, 3_000_000)
        self.assertEqual(r["steps_over_50_ms"], 1)
        self.assertEqual(r["same_as_previous"], 1)
        self.assertEqual(r["submissions"], 4)
        self.assertEqual(r["updated_intervals_ms"]["max"], 54)
        self.assertEqual(r["launch_to_submit_ms"], 7)
        self.assertNotIn("missing", r)
        with self.assertRaises(ValueError):
            presentation(reversed(rows), 1000, 1)
        with self.assertRaises(ValueError):
            presentation(rows, 1000, 100_000_000)

    def test_clock_units_and_repaint(self):
        rows = [(11, 1, 2, 3, 4), (12, 1, 2, 3, 4), (21, 5, 6, 7, 8)]
        r = inspect_rows(rows, [10_000_000, 20_000_000], 4, 1000, 500_000)
        self.assertEqual((r["unique"], r["repeated"], r["missing"]), (2, 1, 0))
        self.assertEqual(r["launch_to_submit_ms"], 10.5)
        self.assertEqual(r["all"]["interval_ms"]["p50"], 10)
        self.assertEqual(r["all"]["sent_to_submit_ms"]["max"], 1)

    def test_partial_stripes_and_reordering_cannot_pass(self):
        rows = [(11, 5, 6, 7, 8), (13, 1, 2, 3, 4), (18, 9, 10, 7, 8)]
        r = inspect_rows(rows, [10, 15, 17], 4, 1_000_000_000, None)
        self.assertEqual((r["unique"], r["invalid"], r["reversed"], r["missing"]), (2, 1, 1, 1))
        self.assertGreater(r["missing_pct"], 33)

    def test_single_stripe_and_startup_are_counted(self):
        rows = [(100 + i, i + 1, 0, 0, 0) for i in range(62)]
        r = inspect_rows(rows, list(range(62)), 1, 1_000_000_000, None)
        self.assertEqual(r["after_first_second"]["interval_ms"]["n"], 1)
        self.assertEqual(r["all"]["interval_ms"]["n"], 61)
        self.assertEqual(quantiles(range(1, 101))["p99"], 99)

    def test_missing_samples_are_unknown(self):
        r = inspect_rows([], [1, 2], 4, 100, None)
        self.assertEqual(r["missing_pct"], 100)
        self.assertIsNone(r["all"]["interval_ms"])
        with self.assertRaises(ValueError):
            inspect_rows([], [], 4, 100, None)


if __name__ == "__main__":
    unittest.main()
