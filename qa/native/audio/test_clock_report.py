"""Compare whole-session QA clock reductions and evidence boundaries."""
import copy
import unittest

from clock_report import reduce_rows, verify


def observations(count):
    for n in range(count):
        t = n * 10_000
        yield {"kind": "A", "reference_us": t, "sr": int(n > 4), "lost": 0, "revision": 1}
        yield {
            "kind": "R", "at_us": t, "clock_us": t + n // 5,
            "position": n * 480, "queued": 2880, "revision": 1,
            "underflows": 0, "decoder_us": 100 if not n else None,
        }
        if n % 2 == 0:
            yield {"kind": "V", "at_us": t, "sr": int(n > 2),
                   "skew_us": -90_000 - n // 5 if n >= 10 else None, "revision": 1}


def summary(rows, count):
    return {
        "rows": len(rows), "authorized_audio": count, "device_events": count,
        "complete": True, "starts": 1, "lost": 0, "underflows": 0,
        "interrupted_samples_after_start": 0, "zero_padding_events": 0,
        "clocks": dict(reduce_rows(rows, True), continuous=True),
    }


class ClockReport(unittest.TestCase):
    def test_observed_clock_time_and_independent_video_coverage(self):
        rows = list(observations(6200))
        data = summary(rows, 6200)
        self.assertEqual(verify(data, rows), "full_csv")
        clocks = data["clocks"]
        self.assertEqual(clocks["mapped_audio"], 6195)
        self.assertEqual(clocks["mapped_video"], 3098)
        self.assertEqual(clocks["valid_video_skews"], 3095)
        self.assertEqual(clocks["skew_signed_us"], [-90_600, -90_100, -90_000])
        self.assertEqual(clocks["skew_abs_us"], [90_600, 91_200, 91_200])
        self.assertEqual(clocks["input_ppm"], 0)
        self.assertEqual(clocks["queue_ppm"], 0)
        self.assertAlmostEqual(clocks["endpoint_ppm"], -20, places=2)
        self.assertAlmostEqual(clocks["skew_ppm"], -20, places=2)
        clocks["endpoint_ppm"] = -23
        with self.assertRaisesRegex(ValueError, "endpoint_ppm"):
            verify(data, rows)

    def test_nearest_ranks_keep_zero_sign_ties_and_real_peak(self):
        rows = [{"kind": "V", "at_us": n, "sr": 1, "skew_us": v, "revision": 1}
                for n, v in enumerate([-1150, -49, 150, 250])]
        c = reduce_rows(rows, True)
        self.assertEqual(c["skew_signed_us"], [0, 300, 300])
        self.assertEqual(c["skew_abs_us"], [200, 1200, 1200])
        self.assertIsNone(c["skew_ppm"])
        rows[0]["skew_us"] = -1_000_001
        c = reduce_rows(rows, True)
        self.assertEqual(c["skew_abs_us"], [None] * 3)
        self.assertEqual(c["skew_outside_histogram"], 1)
        self.assertEqual(c["max_abs_skew_us"], 1_000_001)

    def test_partial_csv_only_confirms_lower_bounds(self):
        rows = list(observations(100))
        data = summary(rows, 100)
        prefix = rows[:30]
        self.assertEqual(verify(data, prefix), "aggregate_and_prefix_counts")
        for key, value in [
            ("mapped_audio", 0), ("video_observations", 10_000),
            ("mapped_video", 10_000), ("skew_histogram_step_us", 200),
            ("valid_video_skews", 10_000), ("skew_outside_histogram", 1),
            ("max_abs_skew_us", 900), ("skew_abs_us", [0, 100, 0]),
            ("skew_signed_us", [-1, 0, 1]), ("input_ppm", float("nan")),
        ]:
            with self.subTest(key=key):
                damaged = copy.deepcopy(data)
                damaged["clocks"][key] = value
                with self.assertRaises(ValueError):
                    verify(damaged, prefix)

    def test_interrupted_streams_and_conflicting_raw_counts(self):
        rows = list(observations(20))
        data = summary(rows, 20)
        rows[0]["lost"] = 1
        with self.assertRaisesRegex(ValueError, "lost"):
            verify(data, rows)
        data["lost"] = 1
        with self.assertRaisesRegex(ValueError, "continuity"):
            verify(data, rows)
        data["clocks"]["continuous"] = False
        self.assertEqual(verify(data, rows), "full_csv")
        data["clocks"]["queue_ppm"] = 0
        with self.assertRaisesRegex(ValueError, "queue_ppm"):
            verify(data, rows)


if __name__ == "__main__":
    unittest.main()
