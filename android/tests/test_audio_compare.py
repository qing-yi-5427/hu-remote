"""Keep experimental audio profiles independent of the release A/B."""

import json
import tempfile
from pathlib import Path
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

if __package__:
    from . import audio_compare as audio, audio_summary as summary, media_cases
else:
    import audio_compare as audio
    import audio_summary as summary
    import media_cases


def trial(ms=100):
    report = media_cases.trial()
    report.update(audioStartMs=ms, senderReports=True, requireOutputTimestamps=True)
    session = report["sessions"][0]
    session["fixture"].update(videoClockHz=24_000, audioSenderReports=15, videoSenderReports=15)
    for index, window in enumerate(session["android"]["windows"], 1):
        window.update(
            audioStartFrames=ms * 48,
            audioBaseMs=ms,
            trackRate=48000, trackMode=1, trackCapacityFrames=9600, trackBufferFrames=4800,
            trackReads=index * 20, trackChanges=0, trackUnavailable=0, trackThresholdFrames=ms * 48,
            headDeltaSamples=index * 90, headDeltaSkipped=0, headDeltaRepeated=index,
            headDeltaP50Ms=-2.5, headDeltaP95Ms=4, headDeltaP99Ms=5,
            audioTargetMs=ms,
            audioStartupTrimMs=0,
            audioDroppedSamples=0,
            audioQueueDrops=0,
            audioUnderruns=0,
            audioErrors=0,
            audioConcealed=0,
            audioRestarts=0,
            correlatedAudio=80,
            correlatedVideo=55,
            audioSenderReports=index * 6,
            videoSenderReports=index * 6,
            rendererConfirmed=True,
            pcmSamples=index * 64,
            pcmExcluded=0,
            renderTimes=index * 75,
            trackTimes=index * 70,
            avPairs=index * 60,
            avSignedP50Ms=-ms,
            audioBackend="MediaCodec",
            audioHardware=False,
            hardware=True,
        )
        window.update(dict.fromkeys(audio.DELAY, ms))
    return report


def row(variant):
    ms = 100 if variant == "A" else 40
    report = trial(ms)
    return {"variant": variant, "flags": audio.assess(report, ms, "3840x2160", 2, 120), "report": report}


class MeasuredAudio(TestCase):
    def test_no_legacy_or_unsupported_profile_before_device_access(self):
        for variant, value in (("A", 60), ("B", 20)):
            with self.assertRaises(ValueError):
                audio.hp.measure(None, variant, audio_start_ms=value)

    def test_no_audio_deltas_when_hardware_changed_or_peer_missed_deadlines(self):
        a, b = row("A"), row("B")
        self.assertEqual(a["flags"] + b["flags"], [])
        pair, = audio.paired([b, a])
        self.assertEqual(pair["windows"][1]["delay"]["avP99Ms"], -60)
        sample = b["report"]["sessions"][0]["android"]["windows"][1]
        sample["hardware"] = False
        self.assertEqual(audio.paired([a, b]), [{"firstRun": 1, "flags": ["codec-changed"]}])
        sample["hardware"] = True
        b["report"]["sessions"][0]["fixture"]["peakAudioSendGapUs"] = 30000
        b["flags"] = audio.assess(b["report"], 40, "3840x2160", 2, 120)
        self.assertIn("source-jitter", b["flags"])
        self.assertNotIn("windows", audio.paired([a, b])[0])

    def test_missing_timestamps_and_wrong_threshold_never_pass(self):
        self.assertIn("clock-input", audio.assess(trial(), 60, "3840x2160", 2, 120))
        for field, flag in (
            ("trackTimes", "clock-output"), ("audioHardware", "codec-missing"),
            ("audioTargetMs", "clock-output"), ("pcmSamples", "clock-output"),
            ("pcmTotalP99Ms", "delay-missing"), ("packetToCommitP95Ms", "delay-missing"),
        ):
            report = trial()
            del report["sessions"][0]["android"]["windows"][0][field]
            self.assertIn(flag, audio.assess(report, 100, "3840x2160", 2, 120))

    def test_same_native_application_for_both_roles_and_abort_on_change(self):
        with tempfile.TemporaryDirectory() as work:
            args = SimpleNamespace(
                output=Path(work) / "measure.json", size="3840x2160", windows=2,
                start_ms=40, seed=1226, pairs=1, refresh=120,
            )
            with (
                patch.object(audio, "environment", return_value={"digest": 1}),
                patch.object(audio.hp, "measure", side_effect=lambda a, v, **kw: trial(kw["audio_start_ms"])) as measure,
            ):
                self.assertTrue(audio.run(args))
                self.assertEqual([c.args[1] for c in measure.call_args_list], ["B", "B"])
                self.assertCountEqual([c.kwargs["audio_start_ms"] for c in measure.call_args_list], [100, 40])
            args.output = Path(work) / "changed.json"
            with (
                patch.object(audio, "environment", side_effect=[1, 1, 2]),
                patch.object(audio.hp, "measure", return_value=trial()),
                self.assertRaises(ValueError),
            ):
                audio.run(args)
            data = json.loads(args.output.read_text())
            self.assertFalse(data["complete"] or data["allPairsComparable"])
            self.assertEqual(len(data["rows"]), 1)

    def test_readback_requires_fresh_real_clock_data_and_stable_reserve(self):
        for key, wrong, expected in (
            ("trackThresholdFrames", 1920, "track-config"), ("trackBufferFrames", 4000, "track-config"),
            ("trackRate", 44100, "track-config"), ("trackMode", 3, "track-config"),
            ("trackMode", 0, "track-config"), ("trackChanges", 1, "track-config"),
            ("trackUnavailable", 1, "track-config"), ("trackCapacityFrames", False, "track-missing"),
            ("headDeltaSamples", 90, "track-clock"), ("headDeltaSkipped", 1, "track-clock"),
            ("trackReads", 20, "track-clock"), ("headDeltaP95Ms", -3.0, "track-distribution"),
            ("headDeltaP50Ms", float("nan"), "track-distribution"),
        ):
            with self.subTest(field=key, value=wrong):
                report = trial()
                last = report["sessions"][0]["android"]["windows"][-1]
                last[key] = wrong
                self.assertIn(expected, audio.assess(report, 100, "3840x2160", 2, 120))

    def test_effective_track_mode_can_invalidate_an_otherwise_clean_pair(self):
        a, b = row("A"), row("B")
        for window in b["report"]["sessions"][0]["android"]["windows"]:
            window["trackMode"] = 0
        self.assertEqual(audio.assess(b["report"], 40, "3840x2160", 2, 120), [])
        self.assertEqual(audio.paired([a, b]), [{"firstRun": 1, "flags": ["track-changed"]}])


def sample():
    order = audio.hp.standard.schedule(1226, 1)
    runs = [row(variant) for variant in order]
    return dict(
        scope="emulator-native-audio", trackReadback=True, complete=True, order=order,
        rows=runs, seed=1226, size="3840x2160", refreshHz=120, windows=2,
        startMs={"A": 100, "B": 40},
        environment=dict.fromkeys(("nativeApk", "instrumentation", "media", "sender"), "f" * 64),
        pairsBminusA=audio.paired(runs), allPairsComparable=True,
    )


def read(record):
    return list(summary.rows(json.dumps(record).encode()))


class AudioSummary(TestCase):
    def test_keep_negative_offset_and_hide_paths(self):
        record = sample()
        record["environment"]["path"] = "private"
        record["rows"][0]["report"]["sessions"][0]["android"]["device"] = "private"
        rows = read(record)
        self.assertEqual([r["window"] for r in rows], [1, 2, 1, 2])
        self.assertEqual({r["avSignedP50Ms"] for r in rows}, {-100, -40})
        self.assertTrue(all(r["comparable"] for r in rows))
        self.assertNotIn("private", str(rows))

    def test_reject_new_threshold_or_edited_gates(self):
        for field, value in (("startMs", {"A": 100, "B": 30}), ("allPairsComparable", False)):
            with self.subTest(field=field), self.assertRaises(summary.schema.probe.ProbeError):
                read(dict(sample(), **{field: value}))
        changed = sample()
        changed["rows"][0]["flags"].append("ignored")
        with self.assertRaises(summary.schema.probe.ProbeError):
            read(changed)

    def test_preserve_missing_window_and_block_incomplete_pairs(self):
        record = sample()
        first = record["rows"][0]
        first["report"]["sessions"][0]["android"]["windows"].pop()
        first["flags"] = audio.assess(
            first["report"], record["startMs"][first["variant"]], "3840x2160", 2, 120,
        )
        record.update(pairsBminusA=audio.paired(record["rows"]), allPairsComparable=False)
        rows = read(record)
        self.assertEqual(len(rows), 4)
        self.assertEqual(rows[1]["observed"], 0)
        self.assertIsNone(rows[1]["avSignedP50Ms"])
        self.assertTrue(all(not row["comparable"] for row in rows))

    def test_removed_readback_marker_does_not_mean_an_old_archive(self):
        record = sample()
        rows = read(record)
        self.assertEqual(rows[0]["headDeltaP50Ms"], -2.5)
        record["trackReadback"] = False
        with self.assertRaises(summary.schema.probe.ProbeError):
            read(record)
        del record["trackReadback"]
        with self.assertRaises(summary.schema.probe.ProbeError):
            read(record)
        for run in record["rows"]:
            for window in run["report"]["sessions"][0]["android"]["windows"]:
                for key in audio.hp.tablet.TRACK_COUNTS + audio.hp.tablet.TRACK_DELTAS:
                    del window[key]
        self.assertNotIn("headDeltaP50Ms", read(record)[0])
