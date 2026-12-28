import unittest
from pathlib import Path
from unittest.mock import patch

from sources import analyze, diagnostic, evidence, summarize


def example():
    samples = []
    for i in range(3):
        video = {
            "gen": 7, "stripes": 2, "commits": 10 + i * 10,
            "correlated_commits": i * 8, "first_correlated_commits": i * 4,
        }
        network = {
            "sender_reports": [i, i, 0, 0, 0],
            "media_units": [100 + i * 100, 25 + i * 25, 25 + i * 25, 0, 0],
            "correlated_units": [i * 100, i * 24, 0, 0, 0],
        }
        samples.append({"t": i * 1000, "network": network, "video": video})
    return {"samples": samples, "retries": 0}


class Sources(unittest.TestCase):
    def test_sender_reports_remain_source_specific(self):
        result = summarize(example())
        audio, first, second = result["sources"]
        self.assertEqual(audio["first_report_seen_ms"], 1000)
        self.assertEqual(audio["units"]["fraction"], 200 / 300)
        self.assertEqual(audio["unmapped_after_first_observation"], 0)
        self.assertEqual(first["unmapped_after_first_observation"], 1)
        self.assertEqual(first["units"]["mapped"], 48)
        self.assertIsNone(second["unmapped_after_first_observation"])
        self.assertIsNone(second["first_report_seen_ms"])
        self.assertEqual(second["units"]["fraction"], 0)
        self.assertEqual(result["first_stripe_in_group"]["fraction"], 8 / 30)
        self.assertEqual(result["committed_stripe"]["fraction"], 16 / 30)

    def test_video_and_older_transport_totals_are_independent(self):
        trace = example()
        del trace["samples"][-1]["network"]
        for row in trace["samples"][:2]:
            row["network"]["media_units"][2] = 0
        result = summarize(trace)
        self.assertEqual(result["latest_video_sample_ms"], 2000)
        self.assertEqual(result["latest_network_sample_ms"], 1000)
        self.assertEqual(result["sources"][1]["units"]["total"], 50)
        self.assertIsNone(result["sources"][2]["units"]["fraction"])

    def test_partial_or_regressing_counters_not_treated_as_coverage(self):
        cases = [
            ("video", "gen", 3), ("video", "stripes", 4),
            ("video", "first_correlated_commits", 1),
            ("video", "correlated_commits", 19), ("video", "commits", -1),
            ("network", "sender_reports", [0, 2, 0, 0, 0]),
            ("network", "sender_reports", [2, 2, 0, 1, 0]),
            ("network", "correlated_units", [200, 50, 0, 0, 0]),
            ("network", "media_units", [300, 75, 75]),
            ("network", "media_units", [300, True, 75, 0, 0]),
        ]
        for section, key, value in cases:
            with self.subTest(key=key, value=value):
                trace = example()
                trace["samples"][-1][section][key] = value
                with self.assertRaises(ValueError):
                    summarize(trace)
        with self.assertRaises(ValueError):
            summarize({**example(), "retries": 1})

    def test_evidence_requires_matching_muted_pcm_and_excludes_extra_fields(self):
        from collections import defaultdict

        sample = example()
        sample["samples"][-1]["audio"] = {
            "decoded": 10, "queue": 480, "silent": 4800, "extra": "excluded",
        }
        summary = defaultdict(int, {
            "clocks": defaultdict(int, {"continuous": True, "extra": "excluded"}),
            "authorized_audio": 10,
            "played": 4320,
            "rendered": 4800,
            "extra": "excluded",
        })
        record = {"summary": summary, "prefix_covers_entire_session": False}
        snapshots = defaultdict(int, {"mute_offset_samples": 480, "extra": "excluded"})
        with patch("drift.analyze", return_value=snapshots):
            report = evidence(sample, record)
            self.assertEqual(report["session"]["final_queue_pairs"], 480)
            self.assertNotIn("excluded", str(report))
            summary["played"] += 1
            with self.assertRaisesRegex(ValueError, "ledger"):
                evidence(sample, record)

    def test_diagnostic_does_not_turn_the_unobserved_last_packet_into_a_pass(self):
        from collections import defaultdict

        window = example()
        audio = {"decoded": 9, "queue": 480, "silent": 4320, "extra": "excluded"}
        window["samples"][-1]["audio"] = audio
        summary = defaultdict(int, {
            "clocks": defaultdict(int, {"continuous": True}),
            "authorized_audio": 10, "played": 3840, "rendered": 4320,
            "water": {"bins": [{"from_us": 30}], "last_at_us": 300},
        })
        record = {"summary": summary, "prefix_covers_entire_session": False}
        snapshots = defaultdict(int, {"mute_offset_samples": 480})
        ledger = {"final_pending_pairs_including_unobserved_tail": 960}
        with (patch("drift.analyze", return_value=snapshots),
              patch("occupancy.analyze", return_value={"ledger": ledger}),
              patch("fixed_projection.project", return_value={}),
              patch("low_water.project", return_value={})):
            with self.assertRaisesRegex(ValueError, "ledger"):
                evidence(window, record)
            data = diagnostic(window, record, Path("continuity-0.json"))
            end = data["terminal_comparison"]
            self.assertIsNone(data["session"]["final_queue_pairs"])
            self.assertFalse(end["same_pcm_ledger"])
            self.assertEqual(end["authorized_minus_last_decoded"], 1)
            self.assertEqual(end["journal_pending_minus_last_queue_pairs"], 480)
            self.assertNotIn("excluded", str(data))
            audio.update(decoded=10, queue=960)
            matched = diagnostic(window, record, Path("continuity-0.json"))
            self.assertTrue(matched["terminal_comparison"]["same_pcm_ledger"])
            self.assertEqual(matched["session"]["final_queue_pairs"], 960)

    def test_equal_duration_snapshots_use_the_original_session_clock(self):
        from drift import interval

        data = example()
        matched = interval(data, 1, 2)
        self.assertEqual([r["t"] for r in matched["samples"]], [1000])
        self.assertEqual(len(data["samples"]), 3)
        self.assertEqual(matched["retries"], data["retries"])
        with self.assertRaises(ValueError):
            interval(data, 1, 1)

    def test_marker_and_valid_skew_use_own_denominator(self):
        import json

        validated = {
            "clock_validation": "aggregate_and_prefix_counts",
            "summary": {"authorized_audio": 296, "clocks": {
                "single_revision": True, "mapped_audio": 197, "video_observations": 29,
                "mapped_video": 15, "valid_video_skews": 12,
            }},
        }
        with (patch.object(Path, "read_text", return_value=json.dumps(example())),
              patch("continuity.analyze", return_value=validated)):
            sample = analyze(Path("window.json"), Path("continuity-0.json"))
            audio = sample["audio_worker"]
            self.assertEqual(audio["audio"]["fraction"], 197 / 296)
            self.assertEqual(audio["video"]["fraction"], 15 / 29)
            self.assertEqual(audio["valid_skew"]["fraction"], 12 / 29)
            validated["summary"]["clocks"]["single_revision"] = False
            with self.assertRaises(ValueError):
                analyze(Path("window.json"), Path("continuity-0.json"))


if __name__ == "__main__":
    unittest.main()
