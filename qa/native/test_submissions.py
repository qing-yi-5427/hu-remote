import unittest

from lan_present import presentation
from submissions import inspect_rows, native_samples, quantiles, source_errors, timing_errors


class Measurements(unittest.TestCase):
    def test_sparse_landscape_preserves_redraws_and_unknown_loss(self):
        rows = [(10, 1, 2, 3, 4), (11, 1, 2, 3, 4), (64, 5, 2, 3, 6), (70, 1, 2, 3, 4)]
        r = presentation(rows, 1000, 3_000_000)
        self.assertEqual(r["steps_over_50_ms"], 1)
        self.assertEqual(r["same_as_previous"], 1)
        self.assertEqual(r["submissions"], 4)
        self.assertEqual(r["updated_intervals_ms"]["max"], 54)
        self.assertEqual(r["launch_to_submit_ms"], 7)
        self.assertNotIn("missing", r)
        with self.assertRaises(ValueError):
            presentation(reversed(rows), 1000, 1)
        with self.assertRaises(ValueError):
            presentation(rows, 1000, 100_000_000)

    def test_clock_units_and_repaint(self):
        rows = [(11, 1, 2, 3, 4), (12, 1, 2, 3, 4), (21, 5, 6, 7, 8)]
        r = inspect_rows(rows, [10_000_000, 20_000_000], 4, 1000, 500_000)
        self.assertEqual((r["unique"], r["repeated"], r["missing"]), (2, 1, 0))
        self.assertEqual(r["launch_to_submit_ms"], 10.5)
        self.assertEqual(r["all"]["interval_ms"]["p50"], 10)
        self.assertEqual(r["all"]["sent_to_submit_ms"]["max"], 1)

    def test_last_packet_brackets_distinguish_interruption_and_invalid_clocks(self):
        rows = [(tick, i + 1, 0, 0, 0) for i, tick in enumerate([10, 14, 27, 40])]
        sent = [10, 20, 30, 40]
        starts = [8, 15, 25, 34]
        r = inspect_rows(rows, sent, 1, 1_000_000_000, 3, sending=starts)
        self.assertEqual(r["all"]["early_submission_count"], 2)
        self.assertEqual(r["all"]["submitted_before_send"], 1)
        self.assertEqual(r["all"]["submitted_during_send"], 1)
        self.assertEqual(r["all"]["sent_to_submit_ms"]["min"], -6 / 1e6)
        self.assertEqual(r["all"]["sending_to_submit_ms"]["min"], -1 / 1e6)
        self.assertEqual(r["send_duration_ms"]["max"], 6 / 1e6)
        self.assertEqual(len(timing_errors(r)), 2)
        old = inspect_rows(rows, sent, 1, 1_000_000_000, 3)
        self.assertNotIn("send_duration_ms", old)
        self.assertEqual(len(timing_errors(old)), 1)
        valid = inspect_rows(rows[:1], sent[:1], 1, 1_000_000_000, 3, sending=starts[:1])
        self.assertEqual(timing_errors(valid), [])
        for bad in ([8, 15, 25], [2, 15, 25, 34], [8, 9, 25, 34], [11, 12, 25, 34], [None] * 4):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                inspect_rows(rows, sent, 1, 1_000_000_000, 3, sending=bad)

    def test_partial_stripes_and_reordering_cannot_pass(self):
        rows = [(11, 5, 6, 7, 8), (13, 1, 2, 3, 4), (18, 9, 10, 7, 8)]
        r = inspect_rows(rows, [10, 15, 17], 4, 1_000_000_000, None)
        self.assertEqual((r["unique"], r["invalid"], r["reversed"], r["missing"]), (2, 1, 1, 1))
        self.assertGreater(r["missing_pct"], 33)

    def test_single_stripe_and_startup_are_counted(self):
        rows = [(100 + i, i + 1, 0, 0, 0) for i in range(62)]
        r = inspect_rows(rows, list(range(62)), 1, 1_000_000_000, None)
        self.assertEqual(r["after_first_second"]["interval_ms"]["n"], 1)
        self.assertEqual(r["all"]["interval_ms"]["n"], 61)
        self.assertEqual(quantiles(range(1, 101))["p99"], 99)

    def test_clocks_and_peer_metadata_are_mandatory(self):
        with self.assertRaises(ValueError):
            inspect_rows([], [20, 10], 4, 1000, None)
        with self.assertRaises(ValueError):
            inspect_rows([(15, 1, 0, 0, 0), (14, 2, 0, 0, 0)], [10, 11], 1, 1000, None)
        session = {
            "offers": 1,
            "stripes": 4,
            "width": 3840,
            "height": 2160,
            "frames": 60,
            "acks": 240,
            "phase": "media-complete",
            "workerStopped": True,
        }
        peer = {"size": (3840, 2160), "stripes": 4, "sent_ns": list(range(60))}
        self.assertEqual(source_errors(session, peer, 1), [])
        for k, bad in {
            "offers": 0,
            "stripes": 1,
            "width": 1920,
            "height": 1080,
            "frames": 61,
            "acks": 239,
            "phase": "media",
            "workerStopped": False,
            "rejectedFeedback": 1,
        }.items():
            with self.subTest(k=k):
                self.assertTrue(source_errors({**session, k: bad}, peer, 1))
        self.assertTrue(source_errors(session, {**peer, "sent_ns": [1]}, 1))

    def test_picture_rate_controls_steady_interval_and_feedback_counts(self):
        for rate in (30, 60, 90, 120, 144):
            sent = [i * 1_000_000_000 // rate for i in range(2 * rate)]
            rows = [(t + 1_000_000, i + 1, 0, 0, 0) for i, t in enumerate(sent)]
            result = inspect_rows(rows, sent, 1, 1_000_000_000, None, rate)
            self.assertEqual(result["after_first_second"]["interval_ms"]["n"], rate - 1)
            self.assertAlmostEqual(result["actual_send_hz"], rate, places=5)
            self.assertEqual(result["source_gaps_over_two_periods"], 0)
            self.assertEqual(result["all"]["submit_gaps_over_two_periods"], 0)
            session = {
                "offers": 1,
                "stripes": 4,
                "width": 3840,
                "height": 2160,
                "frames": 2 * rate,
                "acks": 8 * rate,
                "phase": "media-complete",
                "workerStopped": True,
                "videoHz": rate,
                "videoClockHz": 24000,
                "audioPackets": 200,
                "audioSenderReports": 2,
                "videoSenderReports": 8,
            }
            peer = {
                "size": (3840, 2160),
                "stripes": 4,
                "sent_ns": sent,
                "video_hz": rate,
                "sender_reports": True,
            }
            self.assertEqual(source_errors(session, peer, 2), [])
            for field in (
                "videoHz",
                "videoClockHz",
                "audioPackets",
                "audioSenderReports",
                "videoSenderReports",
            ):
                self.assertTrue(source_errors({**session, field: session[field] - 1}, peer, 2))
            self.assertTrue(source_errors(session, {**peer, "sender_reports": False}, 2))
            with self.assertRaises(ValueError):
                source_errors(session, {**peer, "video_hz": 0}, 2)

    def test_source_and_consumer_stalls_are_not_conflated(self):
        sent = [0, 10_000_000, 43_000_000, 44_000_000]
        rows = [
            (50_000_000 + t, i + 1, 0, 0, 0)
            for i, t in enumerate([0, 8_000_000, 16_000_000, 24_000_000])
        ]
        result = inspect_rows(rows, sent, 1, 1_000_000_000, None, 120)
        self.assertEqual(result["source_gaps_over_two_periods"], 1)
        self.assertEqual(result["all"]["submit_gaps_over_two_periods"], 0)

    def test_native_samples_match_negotiation_and_requested_backend_policy(self):
        video = {"backend": "nvdec-d3d11", "codec": "Hevc", "stripes": 4, "pixels": [3840, 2160]}
        window = {"samples": [{}, {"video": video}], "retries": 0, "endings": []}
        peer = {"size": [3840, 2160], "stripes": 4}
        raw = {"driver_enabled": True, "mode": "hevc"}
        self.assertEqual(native_samples(window, peer, raw), (["nvdec-d3d11"], []))
        for k, bad in (("samples", []), ("retries", 1), ("endings", [[33, "error"]])):
            self.assertTrue(native_samples({**window, k: bad}, peer, raw)[1])
        self.assertTrue(native_samples(window, peer, dict(raw, driver_enabled=False))[1])
        for k, bad in (
            ("backend", None),
            ("codec", "H264"),
            ("stripes", 1),
            ("pixels", [1920, 1080]),
        ):
            with self.subTest(k=k):
                sample = {"video": {**video, k: bad}}
                self.assertTrue(native_samples(dict(window, samples=[sample]), peer, raw)[1])

    def test_missing_samples_are_unknown(self):
        r = inspect_rows([], [1, 2], 4, 100, None)
        self.assertEqual(r["missing_pct"], 100)
        self.assertIsNone(r["all"]["interval_ms"])
        with self.assertRaises(ValueError):
            inspect_rows([], [], 4, 100, None)


if __name__ == "__main__":
    unittest.main()
