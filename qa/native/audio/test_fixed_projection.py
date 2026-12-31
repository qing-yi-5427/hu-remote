import unittest
from pathlib import Path

import fixed_projection as probe
from test_low_water import steady
from water import WIDTH_US, load_prefix


def measured(low_points, mean_points=None):
    if mean_points is None:
        mean_points = [v + 3000 for v in low_points]
    bins = []
    for low, mean in zip(low_points, mean_points, strict=True):
        for _ in range(30):
            bins.append({**steady(low, mean), "from_us": len(bins) * WIDTH_US})
    tail = len(bins) * WIDTH_US
    bins.append({**bins[-1], "partial": True, "from_us": tail})
    return {
        "width_us": WIDTH_US, "partial_tail": True, "capacity_pairs": 1056,
        "bins": bins, "last_at_us": tail + 1_999_999, "overflow_bins": 0, "overflow_rows": 0,
    }


class SingleHoldProjection(unittest.TestCase):
    def setUp(self):
        self.raw = load_prefix(Path(__file__).with_name("soak64.water.csv"))

    def test_stable_network_single_jump_or_mean_only_never_qualifies(self):
        for w in [
            measured([96, 2976, 2976, 2976, 2976]),
            measured([96, 576, 1056, 2976, 3456], [5000] * 5),
            measured([2016] * 5, [3000, 3500, 4000, 5500, 7000]),
            measured([96, 576, 1056, 2016, 2016]),
        ]:
            self.assertIsNone(probe.project(w)["first_active_s"])
        for ppm in (0, 5, 13, 16):
            self.assertIsNone(probe.project(self.raw, seconds=5400, source_ppm=ppm)["first_active_s"])

    def test_positive_drift_surplus_is_delayed_and_bounded(self):
        self.assertIsNone(probe.project(self.raw)["first_active_s"])
        case = probe.project(self.raw, seconds=5400, source_ppm=17.243)
        self.assertEqual(case["scope"], "synthetic_repeat_single_hold")
        self.assertEqual(case["first_active_s"], 3000)
        self.assertEqual(case["command_extra_pairs_range"], [1950, 1950])
        self.assertEqual(case["minimum_active_pairs"], 2073)
        self.assertEqual(case["unverified_or_low_while_active"], 0)
        self.assertAlmostEqual(case["synthetic_growth_ms_range"][0], 52.4872)
        fast = probe.project(self.raw, seconds=5400, source_ppm=80)
        self.assertIsNotNone(fast["possible_overflow_s"])
        self.assertIsNone(fast["synthetic_growth_ms_range"])

    def test_neither_a_low_nor_a_bad_clock_can_rearm_later(self):
        water = measured([96, 576, 1056, 2496, 2016, 3456, 4416, 5376, 6336, 7000])
        index = 30 * 4 + 2
        for key, value, reason in (
            ("min_pairs", 96, "low_water"), ("max_pull_us", 20_001, "unverified_mixer_or_arrivals"),
            ("max_gap_us", 101_000, "unverified_mixer_or_arrivals"),
            ("consumed_pairs", 201 * 480, "unverified_mixer_or_arrivals"),
        ):
            with self.subTest(key=key):
                b = water["bins"][index]
                original = b[key]
                b[key] = value
                case = probe.project(water)
                b[key] = original
                self.assertEqual(case["first_active_s"], 240)
                self.assertEqual(case["withdraw_reason"], reason)
                self.assertEqual(case["withdraw_by_s"], 246)
                self.assertEqual(case["unverified_or_low_while_active"], 1)
                low, high = case["command_extra_pairs_range"]
                self.assertEqual(low, 3.25)
                self.assertLess(high, 5)

    def test_no_future_information_missing_headroom_or_empty_growth(self):
        started = [96, 576, 1056, 2496]
        self.assertIsNone(probe.project(measured(started))["first_active_s"])
        partial = measured(started + [2016, 2016])
        partial["bins"][119]["missing_clock"] = 1
        self.assertIsNone(probe.project(partial)["first_active_s"])
        with self.assertRaises(ValueError):
            probe.project({**self.raw, "capacity_pairs": 2238})
        with self.assertRaises(ValueError):
            probe.project({**self.raw, "drift": {}})
        long = probe.project(measured(started + [4700] * 64))
        self.assertEqual(long["withdraw_reason"], "hold_limit")
        self.assertEqual(long["withdraw_by_s"], 3840)


if __name__ == "__main__":
    unittest.main()
