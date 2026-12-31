import unittest

from jitter import schedule
from timing import (
    control,
    first_stream_clock,
    immediate_pulls,
    interrupted_samples,
    replay,
    reserve,
)


class PullTiming(unittest.TestCase):
    def test_control_estimates_preserve_unknown_and_repeated_values(self):
        missing = control([{"estimate_us": 0, "minimum_us": 2**32 - 1}])
        self.assertIsNone(missing["peak_estimate_us"])
        self.assertIsNone(missing["minimum_us"])
        self.assertIsNone(control([])["span_us"])
        stable = control([{"estimate_us": 75_100, "minimum_us": 75_000}] * 8)
        self.assertEqual(stable["distinct_estimates"], 1)
        self.assertEqual(stable["span_us"], 0)
        varied = control([{"estimate_us": n, "minimum_us": 800}
                          for n in [900, 810, 14_230, 3_300, 3_300]])
        self.assertEqual(varied["span_us"], 13_420)
        self.assertEqual(varied["rise_us"], 13_420)

    def test_steady_network_preserves_start(self):
        for phase in [1000, 5000, 9000]:
            rows = schedule(0, 180_000, 500_000, phase)
            self.assertEqual(replay(rows), replay(rows, adaptive=True))
            self.assertEqual(replay(rows)["underflows"], 0)

    def test_observed_stalls_keep_all_pcm(self):
        rows = schedule(72_000, 180_000, 500_000, 5000)
        old = replay(rows)
        new = replay(rows, adaptive=True)
        self.assertEqual(old["underflows"], 1)
        self.assertEqual(new["underflows"], 0)
        self.assertEqual(new["dropped"], 0)
        self.assertEqual(new["initial_ms"], 100)

    def test_no_lookahead_and_long_outage_still_fails(self):
        unseen = schedule(72_000, 180_000, 0, 5000)
        long = schedule(110_000, 180_000, 500_000, 5000)
        first = replay(unseen, adaptive=True)
        self.assertEqual(first["initial_ms"], 60)
        self.assertGreater(first["underflows"], 0)
        self.assertGreater(replay(long, adaptive=True)["underflows"], 0)

    def test_reserve_has_no_other_steps(self):
        self.assertEqual([reserve(n) // 48 for n in [0, 50_000, 50_001, 70_000, 70_001, 500_000]],
                         [60, 60, 80, 80, 100, 100])

    def test_deferred_writes_do_not_hide_baseline_pulls(self):
        rows = [{"kind": k, "padding": pad, "rendered": n, "revision": 1, "buffer": 1056}
                for k, pad, n in [("R", 576, 480), ("R", 576, 480), ("R", 96, 480),
                                  ("D", 96, 1440), ("R", 576, 1920)]]
        self.assertEqual([r["rendered"] for r in immediate_pulls(rows)],
                         [480, 960, 1440, 1440, 1920])
        rows[3]["rendered"] = 1920
        with self.assertRaises(ValueError):
            immediate_pulls(rows)

    def test_releasing_two_periods_together_preserves_the_pcm_timeline(self):
        rows = [{"rendered": written, "played": played, "revision": revision}
                for revision, written, played in [
                    (1, 480, 0), (1, 960, 480), (1, 960, 480), (1, 1920, 1440),
                    (2, 2400, 1440), (2, 2880, 1920),
                ]]
        self.assertEqual(interrupted_samples(rows), 0)
        rows.append({"rendered": 3360, "played": 1920, "revision": 2})
        self.assertEqual(interrupted_samples(rows), 480)

    def test_device_uses_written_sample_sequence(self):
        rows = [{"revision": 1, "at_us": i * 10000, "padding": 576, "position": pos,
                 "buffer": 1056, "rendered": i * 480, "played": max(i - 2, 0) * 480}
                for i, pos in enumerate([0, 5, 490, 970, 1450, 1930, 2410], 1)]
        heard, margin = first_stream_clock(rows)
        self.assertEqual(heard, 70_000 - round((2410 - 2016) * 1e6 / 48000))
        self.assertEqual(margin["p50"], round(950 * 1e6 / 48000))
