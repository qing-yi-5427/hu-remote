import unittest
from itertools import groupby

from fixed_rate import CYCLES, analyze, frequency_bits


def trial(errors=None, active_windows=2):
    """Construct a short artificial mixer ledger. No device or audio."""
    errors = errors or {}
    control = ("probe_ppm=None requested=48000 nominal=480 size=1056 min_pad=576 "
               "events=400 periods=400 nonstandard=0 frames=192000")
    rows = [control, (f"fixed_schema=1 hold={active_windows} capacity=1056 allocated=2238 "
                      "period=100000 clock_hz=48000")]
    total = written = expected = prior = holds = worst = tick_peak = 0
    pad = minimum = limit = 1056
    for n in range(active_windows + 4):
        active = 2 <= n < active_windows + 2
        changes = int(n >= 2) + int(n >= active_windows + 2)
        events = []
        for tick in range(CYCLES):
            if active:
                expected += 13
            extra = (expected + 1599) // 1600
            pulled = 480 + extra - prior + errors.get((n, tick), 0)
            prior = extra
            if n == 2 and tick == 0:
                pulled += 32
                limit = 1024
            total += pulled
            pad -= pulled
            minimum = min(minimum, pad)
            release = 0 if tick % 53 == 25 else limit - pad
            events.append((pad, release))
            holds += int(release == 0)
            pad += release
            written += release
            actual = total - (1056 - limit) - (n * CYCLES + tick + 1) * 480
            residual = abs(actual * 1600 - expected)
            tick_peak = max(tick_peak, residual)
        worst = max(worst, residual)
        encoded = ",".join(f"{len(list(g))}:{p}:{w}" for (p, w), g in groupby(events))
        rows.append(f"fixed_window={n} ack=1 bits={frequency_bits(active)} changes={changes} "
                    f"position={(n + 1) * 1152000} elapsed={(n + 1) * 240000000} ledger={encoded}")
    rows.append(f"fixed_pulled={total} written={written} logical=1024 prefetch=32 holds={holds} "
                f"min_pad={minimum} boundary_1600={worst} tick_1600={tick_peak} "
                "startup_missing=2 invalid=0 gap=100100 restored=1 valid=1")
    rows.append(control)
    return "\n".join(rows)


class SingleHold(unittest.TestCase):
    def test_every_pull_and_boundary(self):
        report = analyze(trial())
        self.assertTrue(report["passed_continuity_and_one_pair_boundaries"])
        self.assertTrue(report["all_pulls_within_one_pair"])
        self.assertTrue(report["passed_full_transcript"])
        self.assertEqual(report["observed_extra"], 39)
        self.assertEqual(report["expected_extra"], 39)
        self.assertEqual(report["cumulative_residual_24s"], [0, 0, 0.5, 0, 0, 0])
        self.assertEqual(report["endpoint_ppm"], 0)
        self.assertEqual(report["raw_pulled"] - report["written_excluding_prefill"], 32)
        self.assertEqual(report["f32_model_shift_pairs"]["api_f32"], 0)

    def test_failed_boundary_even_when_terminal_total_is_exact(self):
        report = analyze(trial({(2, 1200): 1, (3, 1300): -1}))
        self.assertEqual(report["observed_extra"], report["expected_extra"])
        self.assertEqual(report["peak_abs_residual_24s"], 1.5)
        self.assertFalse(report["passed_continuity_and_one_pair_boundaries"])

    def test_restore_is_observed_and_transients_retained(self):
        failed = analyze(trial({(4, 1200): -1, (5, 100): -1}))
        self.assertFalse(failed["passed_continuity_and_one_pair_boundaries"])
        transient = analyze(trial({(2, 1200): 1, (2, 1210): -1}))
        self.assertTrue(transient["passed_continuity_and_one_pair_boundaries"])
        self.assertFalse(transient["all_pulls_within_one_pair"])
        self.assertFalse(transient["passed_full_transcript"])
        for before, after in [
            ("gap=100100", "gap=200001"), ("restored=1", "restored=0"),
            ("elapsed=240000000", "elapsed=242000000"),
            ("ack=1", "ack=4"), ("changes=2", "changes=3"), ("valid=1", "valid=0"),
            (f"bits={frequency_bits(True)}", f"bits={frequency_bits(False)}"),
        ]:
            report = analyze(trial().replace(before, after, 1))
            self.assertFalse(report["passed_continuity_and_one_pair_boundaries"])

    def test_missing_duplicated_or_corrupted_history(self):
        log = trial()
        with self.assertRaises(ValueError):
            analyze("\n".join(log.splitlines()[1:] + log.splitlines()[:1]))
        for before, after in [
            ("probe_ppm=None", "probe_ppm=Some(0)"), ("hold=2", "hold=0"),
            ("prefetch=32", "prefetch=33"), ("fixed_window=2", "fixed_window=5"),
            ("25:576:480", "24:576:480"), ("25:576:480", "25:576:479"),
            ("startup_missing=2", "startup_missing=?"), ("tick_1600=", "misspelled="),
        ]:
            with self.subTest(field=before):
                self.assertIn(before, log)
                with self.assertRaises(ValueError):
                    analyze(log.replace(before, after, 1))


if __name__ == "__main__":
    unittest.main()
