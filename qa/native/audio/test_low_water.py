import unittest
from pathlib import Path

from low_water import Guard, QuarterGuard, project
from test_demand import burst
from water import load_prefix, replay


def steady(low=96, mean=3200):
    return {
        "min_pairs": low, "sum_pairs": 200 * mean, "max_pairs": mean + 500,
        "pulls": 200, "arrivals": 200, "consumed_pairs": 96_000,
        "max_gap_us": 79_999, "max_pull_us": 10_012, "missing_clock": 0,
        "partial": False, "abnormal": 0, "lost": 0,
        "generation_change": False, "device_restart": False,
    }


class LowWater(unittest.TestCase):
    def test_no_startup_or_average_only_acceleration(self):
        guard = Guard(1056)
        for _ in range(30):
            self.assertEqual(guard.observe(steady()), 0)
        for _ in range(10):
            self.assertEqual(guard.observe(steady(mean=5500)), 0)
        for _ in range(10):
            self.assertEqual(guard.observe(steady(low=3000)), 0)
        for _ in range(2):
            self.assertEqual(guard.observe(steady(low=2900, mean=5400)), 0)
        self.assertEqual(guard.observe(steady(low=2900, mean=5400)), 2)
        self.assertEqual(guard.observe(steady(low=2900, mean=5400)), 4)
        self.assertEqual(guard.observe(steady(low=1583, mean=5400)), 0)

    def test_sparse_restart_clock_loss_and_cap(self):
        for key, value in [
            ("max_gap_us", 101_000), ("max_pull_us", 30_000), ("arrivals", 150),
            ("pulls", 187), ("lost", 1), ("device_restart", True),
            ("generation_change", True), ("missing_clock", 1), ("abnormal", 1),
        ]:
            with self.subTest(key=key):
                guard = Guard(1056)
                for _ in range(30):
                    guard.observe(steady())
                ample = steady(low=3000, mean=6000)
                for _ in range(35):
                    guard.observe(ample)
                self.assertEqual(guard.rate, 40)
                self.assertEqual(guard.observe({**ample, key: value}), 0)
                for _ in range(30):
                    self.assertEqual(guard.observe(ample), 0)

    def test_no_projection_through_ring_overflow(self):
        data = replay(burst(760))
        base = project(data, seconds=5400, source_ppm=0)
        self.assertEqual(base["active_s"], 0)
        self.assertIsNone(base["possible_overflow_s"])
        slow = project(data, seconds=5400, source_ppm=20)
        self.assertGreater(slow["first_active_s"], 60)
        self.assertGreaterEqual(slow["minimum_active_pairs"], 1584)
        self.assertEqual(slow["unverified_or_low_while_active"], 0)
        self.assertLess(slow["simulated_growth_ms"], 108)
        fast = project(data, seconds=5400, source_ppm=80)
        self.assertIsNotNone(fast["possible_overflow_s"])
        self.assertIsNone(fast["simulated_growth_ms"])

    def test_deidentified_real_prefix_and_hypothetical_growth_are_separate(self):
        data = load_prefix(Path(__file__).with_name("soak64.water.csv"))
        measured = project(data)
        self.assertEqual(measured["seconds"], 62)
        self.assertEqual(measured["active_s"], 0)
        self.assertIsNone(measured["simulated_growth_ms"])
        projected = project(data, seconds=5400, source_ppm=17.243)
        self.assertEqual(projected["scope"], "synthetic_repeated_envelope")
        self.assertEqual(projected["first_active_s"], 2326)
        self.assertEqual(projected["minimum_active_pairs"], 1635)
        self.assertEqual(projected["unverified_or_low_while_active"], 0)
        self.assertAlmostEqual(projected["simulated_growth_ms"], 40.1342)

    def test_quarter_hz_policy_requires_clean_growth_across_twenty_four_seconds(self):
        g = QuarterGuard(1056)
        for _ in range(30):
            self.assertEqual(g.observe(steady()), 0)
        for _ in range(12):
            self.assertEqual(g.observe(steady(low=2750)), 0)
        high = steady(low=2750, mean=5200)
        for n in range(7):
            for _ in range(11):
                self.assertEqual(g.observe(high), n * 250)
            self.assertEqual(g.observe(high), (n + 1) * 250)
        self.assertEqual(g.observe(steady(low=1625, mean=5200)), 0)
        for _ in range(11):
            self.assertEqual(g.observe(high), 0)
        self.assertEqual(g.observe(high), 250)
        self.assertEqual(g.observe({**high, "missing_clock": 1}), 0)
        for _ in range(42):
            self.assertEqual(g.observe(high), 0)

    def test_quarter_hz_hypothetical_demand_keeps_prefetch_separate(self):
        data = load_prefix(Path(__file__).with_name("soak64.water.csv"))
        cold = project(data, seconds=5400, source_ppm=0, quarter=True)
        self.assertEqual(cold["active_s"], 0)
        self.assertEqual(cold["assumed_prefetch_pairs"], 0)
        result = project(data, seconds=5400, source_ppm=17.243, quarter=True)
        self.assertEqual(result["first_active_s"], 2344)
        self.assertEqual(result["minimum_active_pairs"], 1731)
        self.assertEqual(result["unverified_or_low_while_active"], 0)
        self.assertEqual(result["assumed_prefetch_pairs"], 32)
        self.assertEqual(result["projected_extra_consumption_pairs"], 2298)
        self.assertAlmostEqual(result["simulated_growth_ms"], 45.2372)
        fast = project(data, seconds=5400, source_ppm=80, quarter=True)
        self.assertIsNotNone(fast["possible_overflow_s"])
        self.assertIsNone(fast["simulated_growth_ms"])
        with self.assertRaisesRegex(ValueError, "rate-controlled"):
            project({**data, "drift": {}}, quarter=True)

    def test_projection_reports_the_old_rate_when_a_low_watermark_forces_a_stop(self):
        base = replay(burst(1200))
        for i, b in enumerate(base["bins"]):
            if 30 <= i < 42:
                b.update(steady(2976, 5000))
            if i == 42:
                b.update(steady(1536, 4000))
        trial = project(base, quarter=True)
        self.assertEqual(trial["first_active_s"], 84)
        self.assertEqual(trial["unverified_or_low_while_active"], 1)
        self.assertEqual(trial["first_unsafe_intervals"], [{
            "start_s": 84, "before_pairs": 1536, "projected_pairs": 1503,
            "max_gap_us": 79999, "max_pull_us": 10012,
        }])

    def test_discontinuous_or_incomplete_record_is_not_a_pattern(self):
        data = replay(burst(760))
        data["bins"][5]["missing_clock"] = 1
        with self.assertRaisesRegex(ValueError, "continuous"):
            project(data, seconds=120, source_ppm=10)
        with self.assertRaises(ValueError):
            project(data, seconds=120, source_ppm=-20)


if __name__ == "__main__":
    unittest.main()
