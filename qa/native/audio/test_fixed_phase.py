"""The deidentified endpoint trace is a known failure, never a passing fixture."""

import unittest
from collections import Counter
from pathlib import Path

from fixed_phase import D, FIRST, audit, forecasts
from test_fixed_rate import trial


class EndpointTrace(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.log = Path(__file__).with_name("fixed-clock-1.txt").read_text(encoding="ascii")
        cls.report, cls.excess = audit(cls.log)

    def test_original_gate_and_crlf_replay(self):
        report = self.report
        gate = report["original_gate"]
        self.assertFalse(gate["passed_full_transcript"])
        self.assertTrue(gate["passed_continuity_and_one_pair_boundaries"])
        self.assertEqual((gate["expected_extra"], gate["observed_extra"]), (234, 234))
        self.assertEqual(gate["peak_abs_residual_24s"], 1)
        self.assertEqual(gate["peak_abs_residual_by_pull"], 1.045)
        self.assertEqual(report["all_pulls"], 38400)
        self.assertEqual(report["active_raw_histogram"], {513: 1, 480: 28565, 481: 234})
        self.assertEqual(report["first_restored_pull"], 479)
        self.assertEqual(audit(self.log.replace("\n", "\r\n")), (report, self.excess))
        with self.assertRaises(ValueError):
            audit(self.log.replace("tick_1600=1672", "tick_1600=1600"))
        broken, _ = audit(self.log.replace("ack=1", "ack=4", 1))
        self.assertFalse(broken["original_gate"]["passed_full_transcript"])
        self.assertIsNone(broken["hypothetical_48s_predictions"])

    def test_all_violations_and_signs(self):
        report = self.report
        self.assertEqual(report["identical_cycles_of_1600"], 18)
        self.assertEqual(report["active_phase_bounds_1600"], [72, 73])
        self.assertEqual(report["episode_lengths"], {5: 108, 6: 126})
        self.assertEqual(report["episode_first_raw"], {481: 234})
        self.assertEqual(report["episodes_without_defer_or_catchup"], 210)
        self.assertEqual(report["excess_release_histogram"],
                         {0: 18, 480: 1032, 481: 222, 960: 12, 961: 12})
        self.assertEqual(report["positive_excess"], 1296)
        self.assertEqual(report["negative_excess"], 0)
        self.assertEqual(report["outside_active_excess"], 0)
        self.assertEqual(Counter(p.error_1600 - D for p in self.excess),
                         {i: 18 for i in range(1, 73)})
        # Whole signed sequence, including the inclusive endpoints of every run.
        expected = []
        for k in range(1, 28801):
            extra = 1 + (13 * k + 72) // D
            error = extra * D - 13 * k
            if abs(error) > D:
                expected.append((FIRST + k, k, extra, error))
        self.assertEqual([(p.n, p.k, p.extra, p.error_1600) for p in self.excess], expected)
        self.assertEqual([p.k for p in self.excess if p.error_1600 == 1672],
                         [856 + D * n for n in range(18)])

    def test_neither_timing_nor_scalar_relabelling(self):
        report = self.report
        self.assertEqual(report["ack_on_off"], [1, 1])
        timing = report["timing_diagnostics_active_only"]
        self.assertEqual(timing["one_period_earlier_count"], 1062)
        self.assertEqual(timing["one_period_later_count"], 1530)
        self.assertEqual(timing["implied_advance_ms_bounds"], [720 / 13, 730 / 13])
        scalar = report["scalar_only_diagnostic"]
        self.assertFalse(scalar["feasible"])
        self.assertEqual(scalar["min_hz_k"], (100 / 118, 118))
        self.assertEqual(scalar["max_hz_k"], (23500 / 28794, 28794))
        models = report["precision_diagnostics"]
        for name, count in (("api_f32", 1296), ("ratio_f32", 1179), ("inverse_ratio_f32", 1123)):
            self.assertEqual(models[name]["excess_count"], count)
            self.assertEqual(models[name]["constant_phase_possible"], name == "api_f32")

    def test_two_probe_predictions_by_direct_integration(self):
        # Use units of 1/(1600*13) pairs to check both limits directly.
        predictions = self.report["hypothetical_48s_predictions"]
        for rate, step in (("0.5", 8), ("1.5", 24)):
            for model, scale in (("fixed_phase", 13), ("fixed_time", step)):
                predicted = predictions[rate][model]
                for shift in (72 * scale, 73 * scale - 1):
                    errors = [
                        (1 + (step * k * 13 + shift) // (D * 13)) * D - step * k
                        for k in range(1, 4801)
                    ]
                    peak = max(map(abs, errors)) / D
                    count = sum(abs(e) > D for e in errors)
                    self.assertEqual(predicted["peak_pairs_range"], [peak, peak])
                    self.assertEqual(predicted["excess_count_range"], [count, count])
                    first = [k for k, e in enumerate(errors[:200], 1) if e > D]
                    self.assertEqual(predicted["unique_first_cycle_excess_k"], first)
        self.assertIsNone(forecasts(73, 73))

    def test_synthetic_pass_and_negative_counterexample(self):
        clean, rows = audit(trial())
        self.assertTrue(clean["original_gate"]["passed_full_transcript"])
        self.assertFalse(rows)
        failed, rows = audit(trial({(2, 1200): -1, (2, 1201): -1, (2, 1210): 1, (2, 1211): 1}))
        self.assertFalse(failed["original_gate"]["passed_full_transcript"])
        self.assertEqual([p.k for p in rows], list(range(1202, 1211)))
        self.assertEqual(failed["negative_excess"], 9)
        self.assertIsNone(failed["hypothetical_48s_predictions"])


if __name__ == "__main__":
    unittest.main()
