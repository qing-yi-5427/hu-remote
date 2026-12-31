import unittest

from soak import (
    arrival_analysis,
    audio_windows,
    changes,
    stripe_clock_analysis,
    stripe_estimates,
    windows,
)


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

    def test_pair_diagnostics_count_only_same_capture_data_within_a_generation(self):
        from itertools import combinations

        def frame(n, gen=1):
            pairs = [
                {
                    "stripes": [a, b],
                    "overlap": n,
                    "equal_rtp": n,
                    "one_mapped": n if a == 0 else 0,
                    "both_mapped": 0,
                    "different_offset": 0,
                    "largest_shift_ticks": 0,
                }
                for a, b in combinations(range(4), 2)
            ]
            return {
                "network": {
                    "media_units": [n + 3, n + 1, n, n, n],
                    "stripe_clocks": {
                        "generation": gen,
                        "unique": [n] * 4,
                        "pairs": pairs,
                        "repeats": 1,
                        "changed_repeats": 0,
                        "too_old": 0,
                    },
                }
            }

        check = stripe_clock_analysis
        data, problems = check([{}, frame(3), frame(7), frame(2, gen=2)], expected=True)
        self.assertFalse(problems)
        self.assertEqual([s["unique"][0] for s in data], [7, 2])
        self.assertFalse(check([{}])[1])
        self.assertTrue(check([{}], expected=True)[1])
        self.assertTrue(check([frame(2), frame(1)])[1])
        missing = {"network": {"media_units": [0] * 5}}
        self.assertTrue(check([frame(2), missing], expected=True)[1])
        for key, bad in (
            ("overlap", 10),
            ("equal_rtp", 4),
            ("stripes", [0, 2]),
            ("one_mapped", -1),
            ("both_mapped", 3),
            ("different_offset", 1),
            ("largest_shift_ticks", 5),
        ):
            with self.subTest(key=key):
                invalid = frame(3)
                invalid["network"]["stripe_clocks"]["pairs"][0][key] = bad
                self.assertTrue(check([invalid])[1])
        invalid = frame(1)
        invalid["network"]["media_units"][2] += 1
        self.assertTrue(check([invalid])[1])

    @staticmethod
    def estimate(n=7, gen=1):
        from itertools import combinations

        return {
            "video": {"gen": gen, "commits": n},
            "audio": {"estimated_video_skew_us": -42123, "estimate_generation": gen},
            "network": {
                "media_units": [n] * 5,
                "correlated_units": [n, n, 0, 0, 0],
                "sender_reports": [2, 2, 0, 0, 0],
                "stripe_clocks": {
                    "generation": gen,
                    "changed_repeats": 0,
                    "too_old": 0,
                    "pairs": [
                        {"one_mapped": n if a == 0 else 0, "equal_rtp": n, "overlap": n}
                        for a, _ in combinations(range(4), 2)
                    ],
                    "estimate": {
                        "units": [0, n - 4, 0, 0],
                        "consistent_intervals": 1,
                        "suspect_intervals": 0,
                        "contradicted": False,
                    },
                },
            },
        }

    def test_direct_and_projected_skew_remain_separate_across_generations(self):
        self.assertEqual(stripe_estimates([{"audio": {"skew_us": 10}}]), (None, []))
        baseline = self.estimate(4)
        baseline["audio"] = {"skew_us": -1000}
        samples = [baseline, self.estimate(6), self.estimate(5, gen=2)]
        result, problems = stripe_estimates(samples, expected=True)
        self.assertEqual(problems, [])
        self.assertEqual(result["direct_snapshots"], 1)
        self.assertEqual(result["estimated_snapshots"], 2)
        self.assertEqual(result["estimated_only_ms"]["p50"], -42.123)
        self.assertEqual(result["estimated_only_abs_ms"]["p50"], 42.123)
        self.assertFalse(result["discarded"])
        self.assertTrue(stripe_estimates(samples)[1])
        self.assertTrue(stripe_estimates(samples, expected=True, clocks_valid=False)[1])
        self.assertTrue(stripe_estimates([self.estimate(4)], expected=True)[1])

    def test_contradictions_withdraw_previous_estimates_without_deleting_direct_samples(self):
        for change in ("different_tick", "too_old", "repeat", "contradicted", "wrong_source"):
            row = self.estimate()
            data = row["network"]["stripe_clocks"]
            match change:
                case "different_tick":
                    data["pairs"][2]["equal_rtp"] -= 1
                case "too_old":
                    data["too_old"] = 1
                case "repeat":
                    data["changed_repeats"] = 1
                case "contradicted":
                    data["estimate"]["contradicted"] = True
                case "wrong_source":
                    data["estimate"]["units"][0] = 1
            row["audio"] = {"skew_us": -30}
            result, errors = stripe_estimates([self.estimate(), row], expected=True)
            self.assertTrue(errors, change)
            self.assertTrue(result["discarded"])
            self.assertIsNone(result["estimated_only_ms"])
            self.assertEqual(result["direct_snapshots"], 1)
            self.assertEqual(result["estimated_snapshots"], 1)

    def test_projection_checks_counter_bounds_direction_and_generation(self):
        for key, value in [
            ("estimate_generation", 2),
            ("skew_us", 5),
            ("estimated_video_skew_us", True),
        ]:
            row = self.estimate()
            row["audio"][key] = value
            self.assertTrue(stripe_estimates([row], expected=True)[1])
        for key, value in [
            ("units", [0, 9, 0, 0]),
            ("units", [0]),
            ("consistent_intervals", 3),
            ("suspect_intervals", -1),
            ("consistent_intervals", 0),
        ]:
            row = self.estimate()
            row["network"]["stripe_clocks"]["estimate"][key] = value
            self.assertTrue(stripe_estimates([row], expected=True)[1])
        self.assertTrue(stripe_estimates([self.estimate(), self.estimate(6)], expected=True)[1])
        self.assertTrue(stripe_estimates([{"network": {"unrelated": 1}}], expected=True)[1])

    def test_underflows_then_counter_reset_are_both_reported(self):
        data = [{"t": i, "audio": {"underflows": n}} for i, n in enumerate([0, 0, 2, 2, 0])]
        self.assertEqual(
            changes(data, "audio", ["underflows"]),
            [{"t_ms": 2, "underflows": 2}, {"t_ms": 4, "underflows": 0}],
        )

    def test_arrival_intersection_keeps_the_latest_sample_of_each_generation(self):
        def sample(gen, count, arrival, notice, both):
            return {
                "video": {
                    "gen": gen,
                    "commits": count + 1,
                    "arrival_timing": {
                        "observations": count,
                        "arrival_reversals": 0,
                        "first_packet_gaps_over_50_ms": arrival,
                        "notice_gaps_over_50_ms": notice,
                        "both_over_50_ms": both,
                        "first_packet_to_notice_us": {"p95_upper": 5400},
                    },
                }
            }

        first = sample(1, 20, 3, 2, 2)
        last = sample(1, 30, 4, 5, 3)
        reset = sample(2, 4, 0, 0, 0)
        result, issues = arrival_analysis([{}, first, last, reset])
        self.assertFalse(issues)
        one, two = result
        self.assertEqual(
            [one[k] for k in ("both_over_50_ms", "arrival_only", "notice_only", "neither")],
            [3, 1, 2, 23],
        )
        self.assertEqual(one["fraction_of_long_notices_with_long_arrival"], 0.6)
        self.assertIsNone(two["fraction_of_long_notices_with_long_arrival"])
        self.assertTrue(arrival_analysis([last, first])[1])
        self.assertTrue(arrival_analysis([sample(1, 5, 3, 3, 1)])[1])
        self.assertTrue(arrival_analysis([sample(1, 5, 0, 1, 1)])[1])
        self.assertEqual(arrival_analysis([{"video": {"gen": 1}}]), ([], []))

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
