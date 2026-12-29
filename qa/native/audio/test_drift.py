"""Deterministic clock drift and invalid measurement boundaries."""

import unittest

from drift import analyze


def run_samples(ppm):
    samples = []
    for n in range(1, 19):
        decoded = n * 10_000
        queued = 2880 + 48 * n * ppm // 10
        audio = {
            "device": 1,
            "decoded": decoded,
            "received": decoded,
            "queue": queued,
            "silent": decoded * 480 - queued + 480,
            "skew_us": -90_000 - n * 100 * ppm,
            "underflows": 0,
            "decode_errors": 0,
            "errors": 0,
            "unavailable": 0,
            "rejected": 0,
            "concealed": 0,
            "dropped": 0,
            "queue_drops": 0,
        }
        samples.append({"t": n * 100_000, "video": {"gen": 1}, "audio": audio})
    return {"samples": samples, "retries": 0}


class Drift(unittest.TestCase):
    def test_measure_device_and_queue_against_common_time(self):
        for ppm in [-20, 0, 20]:
            with self.subTest(ppm=ppm):
                result = analyze(run_samples(ppm))
                self.assertAlmostEqual(result["decoded_vs_wall_ppm"], 0)
                self.assertAlmostEqual(result["submitted_vs_wall_ppm"], -ppm)
                self.assertAlmostEqual(result["queue_ppm"], ppm)
                self.assertAlmostEqual(result["skew_ppm"], -ppm)
                self.assertEqual(result["valid_skews"], 18)
                self.assertEqual(result["mute_offset_samples"], 480)

    def test_missing_sender_reports_do_not_request_synthetic_estimates(self):
        run = run_samples(0)
        for sample in run["samples"]:
            sample["audio"]["skew_us"] = None
        result = analyze(run)
        self.assertEqual(result["valid_skews"], 0)
        self.assertIsNone(result["skew_ppm"])
        self.assertIsNone(result["skew_ms"])

    def test_single_transient_in_flight_is_separate_from_loss(self):
        run = run_samples(20)
        run["samples"][3]["audio"]["received"] += 1
        result = analyze(run)
        self.assertEqual(result["in_flight_observations"], 1)
        self.assertEqual(result["peak_in_flight"], 1)
        run["samples"][-1]["audio"]["received"] += 1
        with self.assertRaises(ValueError):
            analyze(run)

    def test_clock_reset_or_non_continuous_snapshots_invalidate_fit(self):
        for change in [
            {"device": 2},
            {"underflows": 1},
            {"dropped": 480},
            {"queue_drops": 1},
            {"silent": 0},
            {"decode_errors": 1},
        ]:
            with self.subTest(change=change):
                run = run_samples(0)
                run["samples"][3]["audio"].update(change)
                with self.assertRaises(ValueError):
                    analyze(run)
        run = run_samples(0)
        run["samples"][3]["video"]["gen"] = 2
        with self.assertRaises(ValueError):
            analyze(run)
        del run["samples"][3]["video"]
        with self.assertRaises(ValueError):
            analyze(run)
        with self.assertRaises(ValueError):
            analyze(dict(run_samples(0), retries=1))
