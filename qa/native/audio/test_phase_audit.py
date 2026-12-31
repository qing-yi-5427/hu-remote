import json
import unittest
from pathlib import Path

from phase_audit import CYCLES, LEVELS, PERIOD, analyze, explain, rates


def capture(errors=None):
    errors = errors or {}
    control = ("probe_ppm=None requested=48000 nominal=480 size=1056 min_pad=576 "
               "events=400 periods=400 nonstandard=0 frames=192000")
    rows = [control]
    nominal = CYCLES * PERIOD
    total = 0
    for n, level in enumerate(LEVELS):
        extra = level * 6 + errors.get(n, 0)
        total += extra
        rows.append(f"live_step={n} applied_millihz={level * 250} samples={nominal + extra} "
                    f"nominal={nominal} extra={extra}")
    written = nominal * len(LEVELS) + total
    rows.append(f"live_cap=1056 min_padding=63 observed_extra={total}")
    rows.append("live_unexpected=[] prefetch=Some((1, 0, 513)) "
                f"logical=1024 pulled={written + 32} released={written} holds=675")
    rows.append(control)
    return "\n".join(rows)


class PhaseAudit(unittest.TestCase):
    def test_total_and_worst_boundary_are_independent(self):
        self.assertTrue(analyze(capture({1: 1, 2: -1}))["passed_one_pair_boundary"])
        data = analyze(capture({1: 1, 2: 1, 3: -1, 4: -1}))
        self.assertEqual(data["peak_abs_residual"], 2)
        self.assertEqual(data["observed_total_extra"], data["expected_total_extra"])
        self.assertFalse(data["passed_one_pair_boundary"])

    def test_preserve_negative_result_and_wake_phase_bound(self):
        result = analyze(capture({1: 1, 2: -1, 7: -1, 9: -1, 10: -1, 13: -1, 14: -1}))
        self.assertEqual(result["expected_total_extra"], 294)
        self.assertEqual(result["observed_total_extra"], 289)
        self.assertEqual(result["peak_abs_residual"], 5)
        self.assertEqual(result["three_period_command_shift_pairs"], 0.105)

    def test_fixed_bias_and_binary32_cannot_explain_recorded_failure(self):
        path = Path(__file__).resolve().parents[3] / "docs/native/windows-audio-rate.json"
        record = json.loads(path.read_text(encoding="utf-8"))
        inferred = explain(record)
        self.assertEqual(inferred["raw_excess_after_activation_pairs"], [27, 33])
        self.assertEqual(inferred["best_unrestricted_constant_pairs"], 30)
        self.assertEqual(inferred["best_constant_peak_abs_residual_pairs"], 3)
        model = inferred["binary32_models"]
        self.assertEqual(model["api_f32"]["terminal_shift_pairs"], 0)
        self.assertAlmostEqual(model["ratio_f32"]["terminal_shift_pairs"], -0.115723)
        self.assertAlmostEqual(model["inverse_ratio_f32"]["terminal_shift_pairs"], 0.028827)
        self.assertFalse(record["passed_one_pair_boundary"])
        self.assertEqual(rates(13 / 16)["api_f32"], 13 / 16)

    def test_reject_partial_or_impossible_observations(self):
        for before, after in [("holds=675", "holds=100"), ("min_padding=63", "min_padding=47"),
                              ("logical=1024", "logical=1025"), ("live_step=3", "live_step=4"),
                              ("probe_ppm=None", "probe_ppm=Some(0)")]:
            with self.assertRaises(ValueError):
                analyze(capture().replace(before, after))


if __name__ == "__main__":
    unittest.main()
