"""Offline checks of complete, partial, missing and interrupted mixer buckets."""

import copy
import tempfile
import unittest
from pathlib import Path

from test_demand import burst
from water import (
    MAX_BINS,
    WIDTH_US,
    check,
    export_prefix,
    load_prefix,
    replay,
    usable,
    verify,
)


class Water(unittest.TestCase):
    def test_clean_complete_and_partial_csv(self):
        rows = burst(91)
        telemetry = replay(rows)
        self.assertEqual(verify(telemetry, rows, True), "full_csv")
        self.assertEqual(verify(telemetry, rows[:650], False), "full_prefix_bins_and_tail_bounds")
        bins = telemetry["bins"]
        self.assertEqual(len(bins), 4)
        self.assertTrue(telemetry["partial_tail"])
        self.assertFalse(usable(bins[-1]))
        for b in bins[:-1]:
            self.assertTrue(usable(b))
            self.assertEqual(b["min_pairs"], 96)
            self.assertEqual(b["pulls"], 200)
            self.assertEqual(b["consumed_pairs"], 96_000)

    def test_anonymous_export_keeps_counts_and_drops_timestamp_origin(self):
        rows = burst(91)
        original = replay(rows)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "test.water.csv"
            with path.open("w", encoding="utf-8", newline="") as out:
                export_prefix(rows, out)
            data = load_prefix(path)
        origin = original["bins"][0]["from_us"]
        for b in original["bins"]:
            b["from_us"] -= origin
        original["last_at_us"] -= origin
        self.assertEqual(data, original)

    def test_invalid_coverage_and_aggregate_fields(self):
        rows = burst(91)
        original = replay(rows)
        for index, key, value in [
            (0, "missing_clock", -1), (0, "missing_clock", 201),
            (0, "min_pairs", 72), (0, "sum_pairs", 10), (0, "from_us", 1),
            (0, "arrivals", 0), (3, "partial", False),
            (None, "capacity_pairs", 1200), (None, "overflow_bins", 1),
            (None, "overflow_rows", 1), (None, "partial_tail", False),
        ]:
            with self.subTest(key=key, value=value):
                telemetry = copy.deepcopy(original)
                dest = telemetry if index is None else telemetry["bins"][index]
                dest[key] = value
                with self.assertRaises(ValueError):
                    verify(telemetry, rows[:650], False)

    def test_partial_bin_cannot_contradict_prefix(self):
        rows = burst(91)
        data = replay(rows)
        prefix = rows[:650]
        last = replay(prefix)["bins"][-1]
        self.assertIsNotNone(last["min_pairs"])
        bucket = next(b for b in data["bins"] if b["from_us"] == last["from_us"])
        bucket["min_pairs"] = last["min_pairs"] + 1
        with self.assertRaisesRegex(ValueError, "partial"):
            verify(data, prefix, False)

    def test_never_treat_missing_or_mixed_observations_as_clean(self):
        data = replay(burst(30))
        for key in ["generation_change", "device_restart", "missing_clock", "abnormal", "lost"]:
            self.assertFalse(usable({**data["bins"][0], key: True}))
        data["overflow_bins"] = 3
        data["overflow_rows"] = 1
        data["last_at_us"] = data["bins"][0]["from_us"] + (MAX_BINS + 2) * WIDTH_US
        data["bins"][-1]["partial"] = False
        check(data)


if __name__ == "__main__":
    unittest.main()
