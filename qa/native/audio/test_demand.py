import unittest

from demand import Moment, analyze, ledger, project


def burst(repeats):
    # 60 ms of PCM, followed by eight mixer periods per group. The seventh
    # and eighth writes are deferred. A control wake after the eighth pull
    # releases both periods together with 96 pairs still in device padding.
    rows = []
    tick = written = queued = 0

    def packet():
        nonlocal queued
        at = tick * 10_000 + 100
        rows.append({
            "kind": "A", "revision": 1, "at_us": at, "reference_us": at,
            "lost": 0, "variation_us": 0, "max_gap_us": 10_000, "sr": 1,
        })
        queued += 480

    def release(kind, count, padding):
        nonlocal written, queued
        written += count
        queued -= count
        rows.append({
            "kind": kind, "revision": 1,
            "at_us": tick * 10_000 + (200 if kind == "D" else 0),
            "played": written, "rendered": written, "underflows": 0, "padding": padding,
            "queued": queued, "buffer": 1056, "position": 480 * tick,
            "clock_us": 10_000 * tick, "decoder_us": 10 if tick == 1 else None,
        })

    for _ in range(6):
        packet()
    for _ in range(repeats):
        for i in range(8):
            tick += 1
            release("R", 480 if i < 6 else 0, 96 if i == 7 else 576)
        for _ in range(8):
            packet()
        release("D", 960, 96)
    return rows


class Demand(unittest.TestCase):
    def test_same_schedule_and_capacity(self):
        result = analyze(burst(2), [0])
        self.assertEqual(result["scope"], "recorded_csv_only")
        self.assertIsNone(result["input_minus_endpoint_ppm"])
        self.assertEqual(result["capacity_pairs"], 1056)
        self.assertEqual(result["initial_silence_pairs"], 1056)
        self.assertEqual(result["post_start_us"], 150_200)
        self.assertEqual(result["fixed_demand"][0], {
            "ppm": 0,
            "phase": "floor",
            "min_pull_margin": 96,
            "min_release_margin": 0,
            "first_pull_deficit_us": None,
            "first_release_deficit_us": None,
            "changed_period_requests": 0,
        })

    def test_earlier_refill_shortage_is_distinct_from_mixer_deficit(self):
        _, _, moments = ledger(burst(310))
        modest = project(moments, 20, ceiling=False)
        self.assertEqual(modest["min_pull_margin"], 73)
        self.assertEqual(modest["min_release_margin"], -23)
        self.assertIsNone(modest["first_pull_deficit_us"])
        self.assertIsNotNone(modest["first_release_deficit_us"])
        self.assertGreater(modest["changed_period_requests"], 0)
        fast = project(moments, 100, ceiling=False)
        self.assertLess(fast["min_pull_margin"], 0)
        self.assertGreater(fast["first_pull_deficit_us"], fast["first_release_deficit_us"])
        slow = project(moments, -100, ceiling=True)
        self.assertIsNone(slow["first_pull_deficit_us"])
        self.assertIsNone(slow["first_release_deficit_us"])

    def test_fractional_phase_is_cumulative_and_bidirectional(self):
        moments = [Moment(t, 480 * t, 0, 0, True) for t in range(106)]
        for ppm, low, high in [(20, 1, 2), (-20, -2, -1)]:
            for ceiling, expected in [(False, low), (True, high)]:
                p = project(moments, ppm, ceiling=ceiling)
                self.assertEqual(p["changed_period_requests"], abs(expected))
                self.assertEqual(p["min_pull_margin"], min(-expected, 0))
        for invalid in (0.5, 101, -101, True):
            with self.assertRaises(ValueError):
                project(moments, invalid, ceiling=False)

    def test_only_complete_gap_cycles_count_and_fractional_phase_accumulates(self):
        record = analyze(burst(310), [0, 20, 100], 35_000)["arrival_cycles"]
        self.assertEqual(record["gaps"], 310)
        self.assertEqual(record["complete_intervals"], 309)
        self.assertEqual(record["interval_us"]["p50"], 80_000)
        self.assertEqual(record["closing_gap_us"]["p50"], 80_000)
        baseline, slow, _, fast, _ = record["low_water"]
        self.assertEqual(baseline["pull_pairs"]["p05"], 96)
        self.assertEqual(baseline["release_at_zero"], 309)
        self.assertEqual(baseline["release_deficits"], 0)
        self.assertEqual(slow["pull_deficits"], 0)
        self.assertGreater(slow["release_deficits"], 0)
        self.assertGreater(fast["pull_deficits"], 0)
        self.assertGreater(fast["pull_below_48"], fast["pull_deficits"])

    def test_no_inferred_cycles_from_short_unordered_or_regular_inputs(self):
        for n, threshold in [(1, 35_000), (3, 80_000)]:
            result = analyze(burst(n), [0], threshold)["arrival_cycles"]
            self.assertEqual(result["complete_intervals"], 0)
            self.assertNotIn("low_water", result)
        rows = burst(2)
        rows[1]["reference_us"] = 0
        with self.assertRaisesRegex(ValueError, "reordered"):
            analyze(rows, [0], 35_000)

    def test_reject_unverifiable_baseline(self):
        for idx, key, value in (
            (1, "lost", 1), (4, "revision", 2), (5, "kind", "X"),
            (6, "decoder_us", None), (6, "at_us", 0), (8, "padding", 0),
            (9, "buffer", 2238), (11, "queued", 8), (12, "rendered", 2881),
            (12, "underflows", 1), (13, "padding", 577),
        ):
            with self.subTest(idx=idx, key=key):
                rows = burst(2)
                rows[idx][key] = value
                with self.assertRaises(ValueError):
                    ledger(rows)


if __name__ == "__main__":
    unittest.main()
