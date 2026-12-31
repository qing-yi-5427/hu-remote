"""Exercise HP pairing, source checks and measurement boundaries without ADB."""

import json
import tempfile
from pathlib import Path
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

if __package__:
    from . import hp_compare as hp
    from . import hp_summary as summary, media_cases
else:
    import hp_compare as hp
    import hp_summary as summary
    import media_cases


class Comparison(TestCase):
    def test_direct_layer_vote_is_separate_from_grant_and_actual_presentation(self):
        for vote in (False, True):
            report = media_cases.rated_trial(vote)
            self.assertEqual(hp.assess(report, "3840x2160", 2, 120, vote=vote), [])
            self.assertIn("rate-readback", hp.assess(report, "3840x2160", 2, 120, vote=not vote))
            points = report["sessions"][0]["android"]["windows"]
            for key, value in (
                ("surfaceVoteCount", 2), ("surfaceVoteErrors", 1), ("rateChanges", 1), ("appMilliHz", 0),
                ("modeMilliHz", 60_000), ("surfaceVoteMilliHz", 90_000), ("rateReads", 5)
            ):
                self.assertEqual(hp.rate_failures([points[0], dict(points[1], **{key: value})], 120, vote),
                                 ["rate-config"])
            points[-1]["surface"]["fps"] = 43
            self.assertIn("performance", hp.assess(report, "3840x2160", 2, 120, vote=vote))
        self.assertIn("unexpected-panel-vote", media_cases.flags(media_cases.rated_trial(True)))
        self.assertEqual(hp.panel_vote(hp.LEGACY_NATIVE, "A"), None)
        self.assertIs(hp.panel_vote(hp.LEGACY_NATIVE, "B"), False)
        self.assertIs(hp.panel_vote(hp.PANEL_TRIAL, "A"), False)
        self.assertIs(hp.panel_vote(hp.PANEL_TRIAL, "B"), True)
        with self.assertRaises(ValueError):
            hp.run(SimpleNamespace(refresh=60, native_panel_trial=True))

    def test_high_rate_keeps_every_gate_and_rejects_60_hz_aliasing(self):
        for hz in (90, 120, 144):
            def reasons():
                return hp.assess(report, "3840x2160", 2, max(120, hz), source_hz=hz)

            report = media_cases.fast_trial(hz)
            self.assertEqual(reasons(), [])
            self.assertIn("refresh-source", hp.assess(report, "3840x2160", 2, 60, source_hz=hz))
            self.assertIn("source-rate", media_cases.flags(report))
            session = report["sessions"][0]
            session["android"]["windows"][-1]["surface"]["fps"] = hz - 5.1
            self.assertIn("performance", reasons())
            session["android"]["windows"][-1]["surface"]["fps"] = hz - 5
            self.assertEqual(reasons(), [])
            session["android"]["windows"][0]["commitsHz"] = 60
            self.assertIn("performance", reasons())
            session["android"]["windows"][0]["commitsHz"] = hz - 2
            session["fixture"]["peakFrameSendGapUs"] = 1_500_000 // hz + 1
            self.assertIn("source-jitter", reasons())
            session["fixture"]["peakFrameSendGapUs"] -= 2
            self.assertEqual(reasons(), [])
            session["fixture"]["peakAudioSendGapUs"] = 25_000
            self.assertIn("source-jitter", reasons())
            session["fixture"].update(peakAudioSendGapUs=24_999, videoClockHz=24_000)
            self.assertIn("source-clock", reasons())
            report["senderReports"] = True
            self.assertEqual(reasons(), [])
            del session["fixture"]["videoHz"]
            self.assertIn("source-rate", reasons())

    def test_legacy_rate_only_when_no_new_metadata(self):
        report = media_cases.trial()
        peer = report["sessions"][0]["fixture"]
        del peer["videoHz"], peer["videoClockHz"]
        self.assertEqual(media_cases.flags(report), [])
        self.assertIn("source-rate", hp.assess(report, "3840x2160", 2, 120, source_hz=60))
        peer.update(videoHz=60, videoClockHz=90_000)
        self.assertEqual(hp.tablet.fixture_counts(peer)["videoClockHz"], 90_000)

    def test_reject_invalid_rates_before_opening_a_device(self):
        with patch.object(hp, "environment") as adb:
            for hz, burst in ((30, 0), (120, 8334), (144, 0), (120.0, 0), (0, 0)):
                with self.assertRaises(ValueError):
                    hp.run(SimpleNamespace(source_hz=hz, refresh=120, video_burst_us=burst))
            adb.assert_not_called()

    def test_every_window_and_original_requirements_remain_mandatory(self):
        report = media_cases.trial()
        self.assertEqual(media_cases.flags(report), [])
        self.assertIn("raster", hp.assess(report, "1920x1080", 2, 120))
        self.assertIn("refresh", hp.assess(report, "3840x2160", 2, 60))
        self.assertIn("audit", hp.assess(report, "3840x2160", 3, 120))
        for index in (0, 1):
            for metric, value, flag in (
                ("width", 1920, "raster"),
                ("commitsHz", 57.9, "performance"),
                ("underrunsDelta", 1, "audio-underruns"),
                ("renderer", "TextureView", "producer"),
                ("audioFramesHz", None, "missing-window-metric"),
            ):
                report = media_cases.trial()
                report["sessions"][0]["android"]["windows"][index][metric] = value
                self.assertIn(flag, media_cases.flags(report))
            for metric, value in (("fps", 54.99), ("over50ms", 1), ("valid", False)):
                report = media_cases.trial()
                report["sessions"][0]["android"]["windows"][index]["surface"][metric] = value
                self.assertIn("performance", media_cases.flags(report))

    def test_diagnostic_bursts_require_actual_groups_and_do_not_pass_as_stock(self):
        report = media_cases.trial()
        source = report["sessions"][0]["fixture"]
        source.update(videoBurstUs=8000, videoBurstGroups=3000, frames=500)
        self.assertIn("source-burst", media_cases.flags(report))
        self.assertEqual(hp.assess(report, "3840x2160", 2, 120, 8000), [])
        source["videoBurstGroups"] = 500
        self.assertIn("source-burst", hp.assess(report, "3840x2160", 2, 120, 8000))
        del source["videoBurstGroups"]
        self.assertIn("source-burst", hp.assess(report, "3840x2160", 2, 120, 8000))

    def test_dirty_host_or_missing_resource_cannot_pass(self):
        report = media_cases.trial()
        report["performanceLimits"]["minSurfaceHz"] = 40
        report["sessions"][0]["fixture"]["peakAudioSendGapUs"] = 25000
        report["resourceRuns"][0]["measures"]["hostCpuPct"]["max"] = 40.01
        del report["resourceRuns"][0]["measures"]["hostGpuPct"]
        self.assertCountEqual(media_cases.flags(report), ("performance", "source-jitter", "resources", "host-cpu"))
        report = media_cases.trial()
        report["resourceRuns"][0]["partial"] = True
        report["sessions"][0]["android"]["resources"]["finalUnderruns"] = 1
        self.assertCountEqual(media_cases.flags(report), ("resources", "decoder-or-audio"))
        self.assertIn("session-count", media_cases.flags({"sessions": []}))

    def test_never_compute_differences_for_invalid_or_unbalanced_pairs(self):
        a = {"variant": "A", "flags": [], "report": media_cases.trial()}
        b = {"variant": "B", "flags": [], "report": media_cases.trial()}
        b["report"]["sessions"][0]["android"]["windows"][1]["surface"]["p99Ms"] = 17.0
        result = hp.paired([b, a, a, b])
        self.assertEqual(result[0]["windows"], result[1]["windows"])
        self.assertEqual(result[0]["windows"][1]["surface"]["p99Ms"], -2.0)
        b["report"]["resourceRuns"][0]["measures"]["hostCpuPct"]["median"] += 5.1
        self.assertEqual(hp.paired([a, b]), [{"firstRun": 1, "flags": ["load-imbalance"]}])
        a["flags"].append("host-cpu")
        self.assertNotIn("windows", hp.paired([b, a])[0])
        with self.assertRaises(ValueError):
            hp.paired([a, a])

    def test_recheck_installed_inputs_and_keep_bad_trial(self):
        with tempfile.TemporaryDirectory() as folder:
            args = SimpleNamespace(
                output=Path(folder) / "run.json", seed=1226, pairs=1, size="3840x2160", windows=2, refresh=120
            )
            failed = media_cases.rated_trial(False)
            failed["passed"] = False
            with (
                patch.object(hp, "environment", side_effect=({"digest": 1}, {"digest": 1}, {"digest": 2})),
                patch.object(hp, "measure", return_value=failed),
                self.assertRaisesRegex(ValueError, "environment changed"),
            ):
                hp.run(args)
            record = json.loads(args.output.read_text())
            self.assertEqual(len(record["rows"]), 1)
            self.assertFalse(record["complete"])
            self.assertEqual(record["rows"][0]["flags"], ["performance"])

    def test_audited_size_is_distinct_from_the_original_request(self):
        self.assertEqual(hp.CLIENT_REQUEST, "1920x1080")
        self.assertEqual(hp.fixture("1920x1080").name, "media-full.bin")
        self.assertEqual(hp.fixture("3840x2160").name, "media-full-3840x2160.bin")
        with self.assertRaises(ValueError):
            hp.fixture("../elsewhere")


class HpSummary(TestCase):
    def test_independent_source_panel_and_clock_are_checked_before_export(self):
        record = media_cases.sample()
        self.assertNotIn("sourceHz", media_cases.read(record)[0])
        record["sourceHz"] = 90
        for row in record["rows"]:
            row["report"] = media_cases.fast_trial(90)
        record["pairsBminusA"] = hp.paired(record["rows"])
        window = media_cases.read(record)[0]
        self.assertEqual(window["targetHz"], 120)
        self.assertEqual(window["sourceHz"], 90)
        self.assertEqual(window["source_videoHz"], 90)
        self.assertEqual(window["source_videoClockHz"], 90_000)
        for hz in (60, 120, 144, 59.9, None):
            with self.assertRaises(summary.schema.probe.ProbeError):
                media_cases.read(dict(record, sourceHz=hz))
        record["videoBurstUs"] = 11112
        with self.assertRaises(summary.schema.probe.ProbeError):
            media_cases.read(record)

    def test_single_apk_panel_experiment_cannot_be_exported_as_a_release_pair(self):
        record = media_cases.sample()
        record.update(scope=hp.PANEL_TRIAL, sourceHz=60)
        record["environment"]["api"] = 35
        apks = record["environment"]["apkSha256"]
        apks["A"] = apks["B"]
        for row in record["rows"]:
            row["report"] = media_cases.rated_trial(row["variant"] == "B")
        record["pairsBminusA"] = hp.paired(record["rows"])
        windows = media_cases.read(record)
        self.assertEqual({p["scope"] for p in windows}, {"native-panel-vote"})
        self.assertEqual({p["android_surfaceVoteMilliHz"] for p in windows}, {60_000, 120_000})
        self.assertEqual({p["android_panelVote"] for p in windows}, {0, 1})
        for scope in (None, "unknown", hp.LEGACY_NATIVE):
            with self.assertRaises(summary.schema.probe.ProbeError):
                media_cases.read(dict(record, scope=scope))
        del record["scope"]
        with self.assertRaises(summary.schema.probe.ProbeError):
            media_cases.read(record)

    def test_every_window_is_reported_and_local_strings_are_absent(self):
        record = media_cases.sample()
        record["environment"]["localLog"] = "private"
        record["rows"][0]["report"]["sessions"][0]["fixture"]["address"] = "private"
        rows = media_cases.read(record)
        self.assertEqual(len(rows), 4)
        self.assertEqual([row["window"] for row in rows], [1, 2, 1, 2])
        self.assertEqual(rows[-1]["surface_p95Ms"], 18)
        self.assertNotIn("private", str(rows))

    def test_missing_window_is_preserved_and_blocks_both_trials(self):
        record = media_cases.sample()
        first = record["rows"][0]
        first["report"]["sessions"][0]["android"]["windows"].pop()
        first["flags"] = media_cases.flags(first["report"])
        record.update(
            pairsBminusA=hp.paired(record["rows"]), allPairsComparable=False
        )
        rows = media_cases.read(record)
        self.assertEqual([row["observed"] for row in rows], [1, 0, 1, 1])
        self.assertTrue(
            all(row["pairFlags"] and row["comparable"] == 0 for row in rows)
        )

    def test_refuse_renamed_trials_and_tampered_flags(self):
        for path in ("variant", "flags", "pairs", "order", "hash"):
            record = media_cases.sample()
            if path == "variant":
                record["rows"][0]["variant"] = "=x"
            elif path == "flags":
                record["rows"][1]["flags"].append("=private")
            elif path == "pairs":
                record["pairsBminusA"] = []
            elif path == "order":
                record["order"] = record["order"][::-1]
            else:
                record["environment"]["senderSha256"] = "private"
            with self.assertRaises(summary.schema.probe.ProbeError):
                media_cases.read(record)
