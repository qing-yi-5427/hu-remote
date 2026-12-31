"""Check emulator setup and media telemetry with no ADB or network access."""

from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
from pathlib import Path
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch

if __package__:
    from . import tablet
else:
    import tablet

Tablet = tablet.Tablet


KEY = "show_ime_with_hard_keyboard"
READ = ("shell", "settings", "get", "secure", KEY)
ON = ("shell", "settings", "put", "secure", KEY, "1")


class KeyboardFixtureTest(unittest.TestCase):
    def emulator(self, *responses):
        emulator = object.__new__(Tablet)
        emulator.run = Mock(side_effect=responses)
        return emulator

    def test_keeps_enabled_setting(self):
        emulator = self.emulator("1")
        with emulator.software_keyboard():
            pass
        emulator.run.assert_called_once_with(*READ)

    def test_restores_absent_or_disabled_setting_on_failure(self):
        for initial, restore in (("0", ("put", "secure", KEY, "0")), ("null", ("delete", "secure", KEY))):
            with self.subTest(initial=initial):
                emulator = self.emulator(initial, "", "1", "")
                with self.assertRaisesRegex(RuntimeError, "fixture failure"):
                    with emulator.software_keyboard():
                        emulator.run.assert_called_with(*ON)
                        raise RuntimeError("fixture failure")
                self.assertEqual([c.args for c in emulator.run.call_args_list],
                                 [READ, ON, READ, ("shell", "settings", *restore)])

    def test_does_not_overwrite_a_concurrent_change(self):
        emulator = self.emulator("null", "", "0")
        with emulator.software_keyboard():
            pass
        self.assertEqual([c.args for c in emulator.run.call_args_list], [READ, ON, READ])

    def test_refuses_physical_device_before_running_adb(self):
        with self.assertRaises(ValueError):
            Tablet("not-an-emulator")


class MediaWindowsTest(unittest.TestCase):
    def report(self, count=6):
        windows = [dict(tablet.MINIMUM, window=i+1, failed=[], streaming=True, sampleVisible=True,
                        sampleValid=True, reoffering=False, decoder="MediaCodec", audioOutput="AudioTrack",
                        encrypted=True, virtual=True, nativeSrtp=True, audioRunning=True, rejected=0,
                        relayErrors=0, audioErrors=0, audioRejected=0, videoRejected=0, commitsHz=59,
                        videoBatches=120, singleVideoBatches=0, relayCommits=1, videoBatchesDelta=30,
                        sampleStartNs=1000+i, host="private") for i in range(count)]
        resources = dict(avcStarts=1, avcEnds=1, audioStarts=1, audioEnds=1, mediaThreads=0,
                         linkWorkers=0, portsFree=True, releaseErrors=0, finalUnderruns=0, names="private")
        return dict(windows[-1], runNumber=2, cycle=1, pid=100, released=True, windows=windows,
                    maxRejected=0, maxRelayErrors=0, maxAudioErrors=0, settledMs=2200, resources=resources)

    def peer(self, session=1):
        return dict(session=session, offers=1, workerStopped=True, workerStopTimeouts=0, rejectedFeedback=0,
                    videoFeedback=1, audioFeedback=1)

    def test_six_windows_validate_each_delta_release_and_fixture(self):
        raw = self.report()
        sample, = tablet.android_samples(json.dumps(raw), 2, 1, windows=6)
        self.assertEqual(tablet.audit_failures(sample, self.peer(), 6), [])
        self.assertEqual(sample["windows"][0]["videoBatchesDelta"], 30)
        self.assertEqual(sample["windows"][0]["singleVideoBatches"], 0)
        self.assertEqual(sample["resources"]["finalUnderruns"], 0)
        for private in ("private", "sampleStartNs", "runNumber", "pid"):
            self.assertNotIn(private, json.dumps(sample))
        for key, limit in tablet.MINIMUM.items():
            sample["windows"][4][key] = limit - 1
            self.assertEqual(tablet.audit_failures(sample, self.peer(), 6), ["window 5: " + key])
            sample["windows"][4][key] = limit
        for key in ("audioErrors", "rejected", "relayErrors", "videoRejected"):
            sample["windows"][4][key] = 1
            self.assertEqual(tablet.audit_failures(sample, self.peer(), 6), ["window 5: " + key])
            sample["windows"][4][key] = 0
        sample["resources"].update(avcEnds=0, linkWorkers=1, portsFree=False)
        self.assertCountEqual(tablet.audit_failures(sample, dict(self.peer(), rejectedFeedback=1), 6),
                              ["teardown", "avc", "fixture"])

    def test_early_reverse_reject_is_diagnostic_and_still_fails_recovery(self):
        counts = tablet.fixture_counts(dict(self.peer(), rejectedFeedback=1,
                                            rejectedBeforeRestartMedia=1, rejectedVideoFeedback=1,
                                            rejectedAudioFeedback=0, packetData="never export"))
        self.assertEqual(counts["rejectedBeforeRestartMedia"], 1)
        self.assertEqual(counts["rejectedVideoFeedback"], 1)
        self.assertEqual(counts["rejectedAudioFeedback"], 0)
        self.assertNotIn("packetData", counts)
        sample, = tablet.android_samples(json.dumps(self.report()), 2, 1, windows=6)
        self.assertEqual(tablet.audit_failures(sample, counts, 6), ["fixture"])

    def test_order_count_stale_process_and_missing_window(self):
        report = self.report()
        seen = set()
        self.assertFalse(tablet.android_samples(json.dumps(report), 3, 1, windows=6, processes=seen))
        self.assertFalse(seen)
        self.assertTrue(tablet.android_samples(json.dumps(report), 2, 1, windows=6, processes=seen))
        self.assertFalse(tablet.android_samples(json.dumps(report), 2, 1, windows=6, processes=seen))
        self.assertFalse(tablet.android_samples(json.dumps(report), 2, 1, windows=5))
        report["windows"].pop()
        sample, = tablet.android_samples(json.dumps(report), 2, 1, windows=6)
        self.assertEqual(tablet.audit_failures(sample, self.peer(), 6), ["window-count"])
        report["windows"].reverse()
        self.assertFalse(tablet.android_samples(json.dumps(report), 2, 1, windows=6))

    def test_trailing_stats_must_follow_the_frozen_last_window(self):
        report = self.report(2)
        for row in (report, report["windows"][-1]):
            row.update(relaySample=30, finalRelaySample=31, finalRelayAfterMs=0, relayRequestedAt=9999999)
        sample, = tablet.android_samples(json.dumps(report), 2, 1, windows=2)
        self.assertNotIn("relayRequestedAt", json.dumps(sample))
        self.assertEqual(tablet.audit_failures(sample, self.peer(), 2), [])
        for key, value in (("finalRelayAfterMs", -1), ("finalRelaySample", 30), ("finalRelaySample", None)):
            raw = json.loads(json.dumps(report))
            for row in (raw, raw["windows"][-1]):
                row[key] = value
            invalid, = tablet.android_samples(json.dumps(raw), 2, 1, windows=2)
            self.assertEqual(tablet.audit_failures(invalid, self.peer(), 2), ["final-media-stats"])

    def test_failed_long_run_keeps_only_the_matching_completed_prefix(self):
        row = json.dumps(dict(runNumber=2, sample=self.report()))
        old = json.dumps(dict(runNumber=1, sample=self.report()))
        self.assertEqual(json.loads(tablet.partial_report(old, 2, 20))["cycles"], [])
        partial = row + '\n{"runNumber":2,"sample":'
        with tempfile.TemporaryDirectory() as folder, redirect_stdout(StringIO()):
            log = tablet.MediaLog(Path(folder) / "failed.json", windows=6)
            log.observe(json.dumps(self.peer()))
            app = object.__new__(Tablet)
            app.run = Mock(side_effect=["", partial])
            app.test = Mock(side_effect=TimeoutError("stalled"))
            with patch.object(tablet.time, "monotonic_ns", return_value=1), self.assertRaises(TimeoutError):
                app.media(log, cycles=20)
            args, _, timeout = app.test.call_args.args
            self.assertEqual(args[args.index("huHpWindows")+1], "6")
            self.assertGreater(timeout, 20 * (32 + 5 * 7))
            result = json.loads(log.path.read_text(encoding="utf-8"))
        self.assertFalse(result["passed"] or result["complete"])
        self.assertEqual(len(result["sessions"]), 1)
        self.assertEqual(len(result["sessions"][0]["android"]["windows"]), 6)
        self.assertNotIn("private", json.dumps(result))

    def test_middle_window_checks_real_surface_and_commit_rates(self):
        report = self.report()
        report["windows"][2]["commitsHz"] = 30
        surface = Mock()
        surface.result.side_effect = lambda w, previous=None: dict(valid=True, fps=31 if w["window"] == 2 else 60)
        samples = tablet.android_samples(json.dumps(report), 2, 1, surface, 6)
        with tempfile.TemporaryDirectory() as folder, redirect_stdout(StringIO()):
            log = tablet.MediaLog(Path(folder)/"report.json", windows=6, limits=dict(minCommitHz=55, minSurfaceHz=54))
            log.observe(json.dumps(self.peer()))
            with self.assertRaisesRegex(RuntimeError, "window 2 fps"):
                log.record(samples, 1, False)
            result = json.loads(log.path.read_text(encoding="utf-8"))
        self.assertTrue(result["functionalPassed"])
        self.assertFalse(result["passed"] or result["performancePassed"])
        self.assertEqual([x.split("=")[0] for x in result["performanceFailures"]],
                         ["cycle 1 window 2 fps", "cycle 1 window 3 commitsHz"])

    def test_fresh_process_prefix_cannot_pass_and_udp_counts_are_not_overwritten(self):
        report = self.report(1)
        with tempfile.TemporaryDirectory() as folder, redirect_stdout(StringIO()):
            log = tablet.MediaLog(Path(folder)/"report.json", fresh_cycles=2)
            for i in (1, 2):
                report["pid"] += 1
                log.observe(json.dumps(self.peer(i)))
                samples = tablet.android_samples(json.dumps(report), 2, 1, processes=log.processes)
                log.record(samples, 1, False, i)
                result = json.loads(log.path.read_text(encoding="utf-8"))
                self.assertEqual(result["passed"], i == 2)
                self.assertEqual(result["complete"], i == 2)
            self.assertEqual(result["vmUdpRcvbufErrorsDelta"], 3)
            self.assertEqual([r["fixture"]["session"] for r in result["sessions"]], [1, 2])

    def test_windows_and_fresh_process_only_on_disposable_media_runs(self):
        base = ["tablet.py", "--disposable-emulator", "invalid"]
        for args in (["--media-windows", "6"], ["--fresh-process"], ["--media-only", "--media-windows", "0"],
                     ["--media-only", "--media-windows", "13"]):
            with patch.object(sys, "argv", base+args), patch.object(tablet, "Tablet") as lookup, \
                    redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                tablet.main()
            lookup.assert_not_called()
        args = base + ["--media-only", "--media-cycles", "2", "--media-windows", "6", "--fresh-process"]
        with patch.object(sys, "argv", args), patch.object(tablet, "Tablet") as lookup, \
                patch.object(tablet, "fixture", return_value=dict(port=1, bridge=2)):
            tablet.main()
        app = lookup.return_value
        self.assertEqual([c.args[1] for c in app.media.call_args_list], [1, 1])
        self.assertEqual(app.media.call_args.args[0].windows, 6)
        self.assertEqual([c.args for c in app.run.call_args_list],
                         [("shell", "am", "force-stop", "top.qyvega.hu.debug")] * 2)


class MediaTest(unittest.TestCase):
    def test_full_suite_has_four_additional_raw_surface_tests_from_api_34(self):
        for sdk, expected in ((33, 26), (34, 30), (35, 30)):
            with self.subTest(sdk=sdk), patch.object(tablet.time, "monotonic_ns", return_value=1):
                app = object.__new__(Tablet)
                app.test = Mock()
                app.run = Mock(side_effect=[str(sdk), json.dumps(dict(runNumber=2, cycle=1))])
                app.media(Mock(windows=1, processes=None), 1, full=True)
                self.assertEqual(app.test.call_args.args[1], expected)

    def test_native_suite_counts_hevc_lifecycle_and_sparse_planes_without_probe(self):
        with patch.object(tablet.time, "monotonic_ns", return_value=1):
            app = object.__new__(Tablet)
            app.native = True
            app.test = Mock()
            app.run = Mock(return_value=json.dumps(dict(runNumber=2, cycle=1)))
            app.media(Mock(windows=1, processes=None, size=None), 1, full=True)
            self.assertEqual(app.test.call_args.args[1], tablet.NATIVE_TESTS)
            self.assertIn("huResizeFixture", app.test.call_args.args[0])
            self.assertIn("huGuestFixture", app.test.call_args.args[0])
            self.assertIn("huStartupFixture", app.test.call_args.args[0])

    def test_udp_counter_uses_exact_header_and_unsigned_integer(self):
        data = "UdpLite: RcvbufErrors\nUdpLite: 99\nUdp: X  RcvbufErrors Y\nUdp: 11 0 19"
        self.assertEqual(tablet.udp_rcvbuf_errors(data), 0)
        self.assertEqual(tablet.udp_rcvbuf_errors("Udp: RcvbufErrors X\nUdp: 123 0"), 123)
        for invalid in ("", "Permission denied", "Udp: X\nUdp: 1", "Udp: X RcvbufErrors\nUdp: 1",
                        "Udp: RcvbufErrors RcvbufErrors\nUdp: 1 2", "Udp: RcvbufErrors\nUdp: -1",
                        "Udp: RcvbufErrors\nUdp: 18446744073709551616", data + "\n" + data):
            self.assertIsNone(tablet.udp_rcvbuf_errors(invalid))

    def test_udp_delta_is_optional_and_scoped_to_all_cycles_once(self):
        def snmp(value):
            return f"Udp: RcvbufErrors\nUdp: {value}"
        raw = json.dumps(dict(runNumber=2, cycles=[dict(cycle=1), dict(cycle=2)]))
        for start, end, expected in [(snmp(7), snmp(13), 6), (snmp(8), snmp(8), 0),
                                     (snmp(13), snmp(7), None), (PermissionError(), snmp(7), None),
                                     (snmp(7), "missing", None)]:
            with self.subTest(expected=expected), tempfile.TemporaryDirectory() as folder, redirect_stdout(StringIO()):
                log = tablet.MediaLog(Path(folder) / "report.json")
                for index in (1, 2):
                    log.observe(json.dumps(dict(session=index, offers=1)))
                emulator = object.__new__(Tablet)
                emulator.run = Mock(side_effect=[start, end, raw])
                emulator.test = Mock(side_effect=lambda *args: self.assertEqual(emulator.run.call_count, 1))
                with patch.object(tablet.time, "monotonic_ns", return_value=1):
                    emulator.media(log, 2, measure_udp=True)
                self.assertEqual(emulator.run.call_count, 3)
                result = json.loads(log.path.read_text(encoding="utf-8"))
                self.assertTrue(result["passed"])
                self.assertEqual(result.get("vmUdpRcvbufErrorsDelta"), expected)
                self.assertEqual(json.dumps(result).count("vmUdpRcvbufErrorsDelta"), int(expected is not None))

    def test_single_cycle_preserves_zero_and_filters_arbitrary_fields(self):
        point = dict(rejected=0, deltaValid=False, renderer="TextureView", rendererConfirmed=True, user="private",
                     sinkGeneration=2, relayAgeMs=351, audioFrames=float("nan"))
        data = dict(runNumber=5, cycle=1, renderer="unapproved", decoder="private", encrypted=True,
                    rejected=0, maxRejected=16, peakBatchUs=198603, peakFlushUs=55994, observations=[point] * 100,
                    feedback="private", error="private", host="private", audioQueueMs=float("inf"))
        row, = tablet.android_samples(json.dumps(data), 5, 1)
        self.assertEqual(len(row.pop("observations")), 80)
        self.assertEqual(row, dict(cycle=1, encrypted=True, rejected=0, maxRejected=16,
                                   peakBatchUs=198603, peakFlushUs=55994))
        self.assertEqual(tablet.android_counts(point, True),
                         dict(rejected=0, deltaValid=False, renderer="TextureView", rendererConfirmed=True,
                              sinkGeneration=2, relayAgeMs=351))

    def test_renderer_needs_native_confirmation(self):
        for confirmed in (None, False, True):
            source = dict(renderer="TextureView", rendererConfirmed=confirmed)
            for point in (False, True):
                self.assertEqual("renderer" in tablet.android_counts(source, point), confirmed is True)
        self.assertNotIn("renderer", tablet.android_counts(dict(renderer="private", rendererConfirmed=True)))

    def test_run_and_cycle_numbers_reject_stale_or_misordered_reports(self):
        data = dict(runNumber=5, cycles=[dict(cycle=1), dict(cycle=2)])
        self.assertEqual(tablet.android_samples(json.dumps(data), 6, 2), [])
        data["cycles"].reverse()
        self.assertEqual(tablet.android_samples(json.dumps(data), 5, 2), [])
        self.assertEqual(tablet.android_samples("null", 5, 1), [])

    def test_full_suite_and_additional_cycles_match_fixture_in_order(self):
        with tempfile.TemporaryDirectory() as folder, redirect_stdout(StringIO()) as console:
            path = Path(folder) / "stats.json"
            log = tablet.MediaLog(path)
            for i in range(1, 5):
                log.observe(json.dumps(dict(session=i, frames=i * 100, offers=2, requestedStripes=[1, 4, "private"],
                    host="private", offerEvents=[dict(offer=2, atMs=14, startsMedia=True, address="private")])))
            log.record([dict(cycle=1, rejected=0)], 1, False)
            rows = [dict(cycle=i, sinkGeneration=2, observations=[dict(deltaValid=False)]) for i in range(1, 4)]
            log.record(tablet.android_samples(json.dumps(dict(runNumber=4, cycles=rows)), 4, 3), 3, False)
            text = path.read_text(encoding="utf-8")
            self.assertNotIn("private", text + console.getvalue())
            result = json.loads(text)
            self.assertTrue(result["passed"])
            self.assertEqual([(s["android"]["cycle"], s["fixture"]["frames"]) for s in result["sessions"]],
                             [(1, 100), (1, 200), (2, 300), (3, 400)])
            self.assertEqual(result["sessions"][-1]["fixture"]["requestedStripes"], [1, 4])
            self.assertEqual(result["sessions"][-1]["fixture"]["offerEvents"][0]["atMs"], 14)
            self.assertEqual(list(Path(folder).iterdir()), [path])

    def test_partial_failure_keeps_all_available_cycles_and_original_error(self):
        with tempfile.TemporaryDirectory() as folder, redirect_stdout(StringIO()):
            log = tablet.MediaLog(Path(folder) / "failure.json")
            for i in range(1, 3):
                log.observe(json.dumps(dict(session=i, offers=i, rejectedFeedback=0)))
            emulator = object.__new__(Tablet)
            emulator.test = Mock(side_effect=RuntimeError("case failed"))
            raw = json.dumps(dict(runNumber=2, cycles=[
                dict(cycle=1, rejected=0), dict(cycle=2, rejected=16, error="media-verification")]))
            emulator.run = Mock(side_effect=["Udp: RcvbufErrors\nUdp: 1", "Udp: RcvbufErrors\nUdp: 9", raw])
            with patch.object(tablet.time, "monotonic_ns", return_value=1):
                with self.assertRaisesRegex(RuntimeError, "case failed"):
                    emulator.media(log, measure_udp=True)
            result = json.loads(log.path.read_text(encoding="utf-8"))
            self.assertFalse(result["passed"])
            self.assertFalse(result["complete"])
            self.assertEqual(result["vmUdpRcvbufErrorsDelta"], 8)
            self.assertEqual(result["sessions"][1]["android"]["rejected"], 16)
            self.assertEqual(result["sessions"][1]["fixture"]["rejectedFeedback"], 0)
            self.assertEqual(result["sessions"][1]["fixture"]["offers"], 2)

    def test_reoffer_must_start_media_after_pause(self):
        after = dict(elapsedPollMs=6500, streaming=True, sinkGeneration=2, reofferGeneration=1,
                     hpGeneration=1, audioGeneration=1, commits=3)
        before = dict(after, elapsedPollMs=2400, sinkGeneration=1, reofferGeneration=0, commits=105)
        sample = dict(after, cycle=1, sampleValid=True, sampleStartMs=6500, sampleMs=5100, commits=300,
                      observations=[before, after])
        for offer, starts, passed in [(1, True, False), (2, False, False), (2, True, True)]:
            with self.subTest(offer=offer, starts=starts), redirect_stdout(StringIO()):
                log = tablet.MediaLog(pause_ms=4500, require_reoffer=True)
                log.observe(json.dumps(dict(session=1, pauseCount=1, pauseAtOffer=1, sessionElapsedMs=11600,
                                          pauseAtMs=3010, pauseElapsedMs=3090, pauseInterrupted=True,
                                          offerEvents=[dict(offer=offer, startsMedia=starts, atMs=6100)])))
                if passed:
                    log.record([sample], 1, False)
                else:
                    with self.assertRaises(RuntimeError):
                        log.record([sample], 1, False)
                self.assertEqual(log.sessions[0]["reofferedAfterPause"], passed)
                self.assertEqual(log.sessions[0]["stableAfterReoffer"], passed)
        fixture = log.fixtures[1]
        for invalid in (dict(sample, sampleMs=4999), dict(sample, sampleStartMs=2400),
                        dict(sample, sinkGeneration=3), dict(sample, observations=[after])):
            self.assertEqual(tablet.recovery_evidence(invalid, fixture), (True, False))
        self.assertEqual(tablet.recovery_evidence(sample, dict(fixture, sessionElapsedMs=8100)), (True, False))
        # A later stable window must not turn a 76 ms overload recovery into
        # evidence that the client's three-second silence timer was exercised.
        early = dict(fixture, pauseAtMs=3304, pauseElapsedMs=76, sessionElapsedMs=16849,
                     offerEvents=[dict(offer=2, startsMedia=True, atMs=3380),
                                  dict(offer=3, startsMedia=True, atMs=7353)])
        log = tablet.MediaLog(pause_ms=4500, require_reoffer=True)
        log.observe(json.dumps(early))
        with redirect_stdout(StringIO()), self.assertRaises(RuntimeError):
            log.record([sample], 1, False)
        self.assertTrue(log.sessions[0]["stableAfterReoffer"])
        self.assertFalse(log.sessions[0]["reofferedAfter3sPause"])
        self.assertFalse(tablet.long_pause_reoffer(dict(early, pauseElapsedMs=3500)))
        self.assertFalse(tablet.long_pause_reoffer(dict(fixture, pauseInterrupted=False)))
        self.assertFalse(tablet.long_pause_reoffer(dict(fixture, pauseElapsedMs=2999)))
        self.assertTrue(tablet.long_pause_reoffer(dict(fixture, pauseAtMs=3100, pauseElapsedMs=3000)))

    def test_sink_counters_and_window_deltas_are_distinct(self):
        point = dict(submitted=500, referenceOnly=30, catchUps=2, supersededOutputs=4,
                     processingQueueSize=9, oldestQueuedAgeMs=79.2, pendingCommits=2)
        sample = dict(point, submittedDelta=300, referenceOnlyDelta=20, catchUpsDelta=1, supersededOutputsDelta=0)
        self.assertEqual(tablet.android_counts(sample), sample)
        self.assertEqual(tablet.android_counts(sample, point=True), point)

    def test_tunnel_video_keeps_cycles_and_stable_window_separate(self):
        whole = dict(packets=11203, packetsPerSecond=927, durationMs=12085.1,
                     gapsGe25ms=7, gapsGt50ms=2, peakGapUs=3010023.5)
        stable = dict(packets=6701, packetsPerSecond=1320, durationMs=5075.3,
                      gapsGe25ms=2, gapsGt50ms=0, peakGapUs=50000)
        row = dict(cycle=1, tunnelVideo=dict(whole, startNs=123, payload="private"),
                   sampleTunnelVideo=dict(stable, previousNs=456, peakFrameSendGapUs=999))
        failed = dict(cycle=2, tunnelVideo=dict(packets=0, gapsGe25ms=0, gapsGt50ms=0), error="timeout")
        rows = tablet.android_samples(json.dumps(dict(runNumber=3, cycles=[row, failed])), 3, 2)
        self.assertEqual(rows, [dict(cycle=1, tunnelVideo=whole, sampleTunnelVideo=stable), failed])
        self.assertEqual(tablet.android_counts(row, point=True), {})
        self.assertEqual(tablet.fixture_counts(dict(row, peakFrameSendGapUs=13590)), dict(peakFrameSendGapUs=13590))

    def test_tunnel_video_omits_legacy_or_invalid_measurements(self):
        for old in ({}, dict(tunnelVideo=None, sampleTunnelVideo="private"),
                    dict(tunnelVideo=dict(packets=True, durationMs=float("inf"), peakGapUs="private"),
                         sampleTunnelVideo=dict(gapsGe25ms=float("nan"), gapsGt50ms=2**53))):
            self.assertEqual(tablet.android_counts(old), {})

    def test_gap_measurements_keep_only_numeric_summaries_and_never_imply_zero(self):
        data = dict(audioReceiveGaps=0, audioReceiveGapPeakUs=25101, audioReceiveGapsBlocked=0,
                    videoReceiveGaps=3, videoReceiveGapPeakUs=121000, videoReceiveGapsBlocked=1,
                    audioDeliveryGaps=2, audioDeliveryGapPeakUs=98000,
                    videoDeliveryGaps=2, videoDeliveryGapPeakUs=132010, submitGaps=1, submitGapPeakUs=131000)
        deltas = {k + "Delta": 0 for k in data if not k.endswith("PeakUs")}
        partial = dict(deltas, videoReceiveGapPeakUsDelta=124, submitGapPeakUsDelta=456)
        self.assertEqual(tablet.android_counts(partial), deltas)
        self.assertEqual(tablet.android_counts(partial, True), {})
        for point in (False, True):
            report = dict(data, rawPacket="secret", receiveClockNs=150, sourcePort=1000, unknownGapUs=987)
            self.assertEqual(tablet.android_counts(report, point), data)
            self.assertEqual(tablet.android_counts({}, point), {})
            bad = dict(videoReceiveGaps=True, audioDeliveryGapPeakUs=float("nan"),
                       audioReceiveGaps="123", submitGapPeakUs={"time": 4})
            self.assertEqual(tablet.android_counts(bad, point), {})

    def test_optional_relay_metrics_omit_missing_values_but_keep_zero(self):
        new = dict(peakBatchFeedUs=160, peakBatchFlushUs=41, peakBatchChannel=0, peakBatchAccepted=4,
                   audioQueuePeakBytes=0, videoQueuePeakBytes=128500, audioBurstHits=0, videoBurstHits=3)
        for point in (False, True):
            self.assertEqual(tablet.android_counts(new, point), new)
            old = dict(peakBatchUs=206, peakBatchChannel=None, audioBurstHits="0")
            self.assertEqual(tablet.android_counts(old, point), dict(peakBatchUs=206))
        self.assertEqual(tablet.android_counts(dict(peakPollRoundTripMs=0)), dict(peakPollRoundTripMs=0))

    def test_bad_schedule_rejected_before_device_lookup(self):
        for args in (["--media-pause-ms", "200"], ["--media-only", "--media-pause-ms", "5001"],
                     ["--media-only", "--require-reoffer"], ["--media-cycles", "2"], ["--measure-udp"],
                     ["--audio-start-ms", "40"],
                     ["--media-only", "--native", "--sender-reports", "--audio-start-ms", "40"],
                     ["--media-only", "--native", "--sender-reports", "--require-output-timestamps",
                      "--media-stripes", "4", "--audio-start-ms", "40"],
                     ["--media-only", "--native", "--sender-reports", "--require-output-timestamps",
                      "--audio-start-ms", "25"],
                     ["--repeat-media", "--min-commit-hz", "50"], ["--media-only", "--min-commit-hz", "nan"],
                     ["--media-only", "--min-commit-hz", "0"], ["--media-only", "--min-surface-hz", "60"],
                     ["--media-only", "--measure-surface", "--min-surface-hz", "1e999"],
                     ["--media-only", "--max-surface-over50ms", "0"],
                     ["--media-only", "--measure-surface", "--max-surface-over50ms", "-1"],
                     ["--media-only", "--require-continuity"],
                     ["--media-only", "--measure-udp", "--require-continuity", "--media-pause-ms", "200"]):
            with patch.object(sys, "argv", ["tablet.py", "--disposable-emulator", "invalid", *args]), \
                    patch.object(tablet, "Tablet") as lookup, redirect_stderr(StringIO()):
                with self.assertRaises(SystemExit):
                    tablet.main()
                lookup.assert_not_called()

    def test_performance_requirements_apply_per_cycle_and_preserve_functional_result(self):
        args = ["tablet.py", "--disposable-emulator", "invalid", "--media-only", "--media-cycles", "2",
                "--min-commit-hz", "58.5", "--measure-surface", "--min-surface-hz", "55",
                "--max-surface-over50ms", "0", "--require-continuity", "--measure-udp"]
        with patch.object(sys, "argv", args), patch.object(tablet, "Tablet") as lookup, \
                patch.object(tablet, "fixture", return_value=dict(port=1, bridge=2)):
            tablet.main()
        call = lookup.return_value.media.call_args
        self.assertEqual(call.kwargs, dict(measure_surface=True, measure_udp=True))
        limits = call.args[0].limits
        self.assertEqual(limits, dict(minCommitHz=58.5, minSurfaceHz=55, maxSurfaceOver50ms=0, requireContinuity=True))
        first = dict(streaming=True, reoffering=False, sampleValid=True, sampleVisible=True, sampleMs=5000,
                     reofferGeneration=0, assemblyStalls=0, invalidWindows=0, maxRejected=0, rejected=0,
                     commitsHz=58.5, updatesHz=120, surface=dict(valid=True, fps=55, over50ms=0))
        slow = dict(first, commitsHz=58.4, surface=dict(valid=True, fps=54.99, over50ms=1))
        for second, selected in ((first, limits), (slow, limits), (slow, None)):
            with self.subTest(second=second, selected=selected), tempfile.TemporaryDirectory() as folder, \
                    redirect_stdout(StringIO()):
                log = tablet.MediaLog(Path(folder) / "report.json", limits=selected)
                for index in (1, 2):
                    log.observe(json.dumps(dict(session=index, offers=1, rejectedFeedback=0)))
                passed = second is first or selected is None
                if passed:
                    log.record([first, second], 2, False, 0)
                else:
                    with self.assertRaisesRegex(RuntimeError, "cycle 2 commitsHz"):
                        log.record([first, second], 2, False, 0)
                report = json.loads(log.path.read_text(encoding="utf-8"))
                self.assertEqual(report["passed"], passed)
                if not selected:
                    self.assertNotIn("performancePassed", report)
                    continue
                self.assertTrue(report["functionalPassed"])
                self.assertEqual(report["performancePassed"], passed)
                self.assertEqual(report["performanceLimits"], limits)
                self.assertEqual([s.split("=")[0] for s in report["performanceFailures"]],
                                 [] if passed else ["cycle 2 commitsHz", "cycle 2 fps", "cycle 2 over50ms"])

    def test_continuity_needs_explicit_zeroes_and_valid_windows(self):
        sample = dict(streaming=True, reoffering=False, sampleValid=True, sampleVisible=True, sampleMs=5100,
                      reofferGeneration=1, assemblyStalls=2, invalidWindows=1, maxRejected=7, rejected=0)
        row = dict(index=1, android=sample, fixture=dict(offers=2, rejectedFeedback=3))
        limits = dict(requireContinuity=True)
        errors = tablet.performance_failures([row], limits, 5)
        for cause in ("reofferGeneration=1", "assemblyStalls=2", "invalidWindows=1", "maxRejected=7",
                      "offers=2", "rejectedFeedback=3", "vmUdpRcvbufErrorsDelta=5"):
            self.assertIn(cause, " ".join(errors))
        self.assertIn("vmUdpRcvbufErrorsDelta=unavailable", " ".join(tablet.performance_failures([row], limits, None)))
        # A planned recovery may use a rate gate on the final stable sample.
        self.assertEqual(tablet.performance_failures([dict(row, android=dict(sample, commitsHz=60))],
                                                     dict(minCommitHz=59), None), [])
        for changes, cause in ((dict(sampleValid=False), "sampleValid"), (dict(sampleMs=4999), "sampleMs"),
                               (dict(reoffering=True), "reoffering"), (dict(rejected=3), "rejected=3")):
            errors = tablet.performance_failures([dict(row, android=dict(sample, **changes))], limits, 0)
            self.assertIn(cause, " ".join(errors))

    def test_surface_limits_never_fall_back_to_app_metrics(self):
        app = dict(streaming=True, reoffering=False, sampleValid=True, sampleVisible=True, sampleMs=5000,
                   commitsHz=60, updatesHz=120, surface=dict(valid=True, fps=120, over50ms=0))
        row = dict(index=1, android=tablet.android_counts(app), fixture={})
        limits = dict(minSurfaceHz=55, maxSurfaceOver50ms=0)
        self.assertIn("unavailable", " ".join(tablet.performance_failures([row], limits, None)))
        row["android"]["surface"] = dict(valid=False, fps=120, over50ms=0, reason="history-gap")
        self.assertIn("history-gap", " ".join(tablet.performance_failures([row], limits, None)))
        row["android"]["surface"] = dict(valid=True, fps=float("nan"))
        self.assertEqual(len(tablet.performance_failures([row], limits, None)), 2)

    def test_performance_diagnostics_do_not_mask_an_instrumentation_failure(self):
        with tempfile.TemporaryDirectory() as folder, redirect_stdout(StringIO()):
            log = tablet.MediaLog(Path(folder) / "report.json", limits=dict(requireContinuity=True))
            log.observe(json.dumps(dict(session=1, offers=1, rejectedFeedback=0)))
            emulator = object.__new__(Tablet)
            emulator.test = Mock(side_effect=RuntimeError("original failure"))
            emulator.run = Mock(side_effect=["missing", "missing", json.dumps(
                dict(runNumber=2, cycle=1, error="media-verification", maxRejected=4))])
            with patch.object(tablet.time, "monotonic_ns", return_value=1), self.assertRaisesRegex(
                    RuntimeError, "original failure"):
                emulator.media(log, 1, measure_udp=True)
            report = json.loads(log.path.read_text(encoding="utf-8"))
            self.assertFalse(report["functionalPassed"] or report["performancePassed"] or report["passed"])
            errors = " ".join(report["performanceFailures"])
            self.assertIn("maxRejected=4", errors)
            self.assertIn("assemblyStalls=unavailable", errors)

    def sender(self):
        # Only exercise scheduling. No peer initialization, sockets, media or key material.
        with patch.object(sys, "path", [str(tablet.HERE), *sys.path]):
            from hp_fixture import HighPerformance
        peer = object.__new__(HighPerformance)
        peer.session_start = time.perf_counter()
        peer.stats = dict(offers=1, frames=180, pauseCount=0)
        peer.pause_ms = 5000
        peer.paused_at = None
        peer.stop = threading.Event()
        return peer

    def test_send_gaps_exclude_inter_offer_time(self):
        peer = self.sender()
        with patch.object(time, "perf_counter_ns", side_effect=[0, 10_000_000, 210_000_000, 3_000_000_000, 3_010_000_000]):
            audio = peer.sent_at("peakAudioSendGapUs", None)
            frame = peer.sent_at("peakFrameSendGapUs", None)
            self.assertNotIn("peakFrameSendGapUs", peer.stats)
            peer.sent_at("peakAudioSendGapUs", audio)
            # First complete frame after replacement has no same-worker predecessor.
            frame = peer.sent_at("peakFrameSendGapUs", None)
            peer.sent_at("peakFrameSendGapUs", frame)
        saved = tablet.fixture_counts(peer.stats)
        self.assertEqual(saved["peakAudioSendGapUs"], 210_000)
        self.assertEqual(saved["peakFrameSendGapUs"], 10_000)

    def test_hung_sender_cannot_be_reused_on_a_reoffer(self):
        peer = self.sender()
        peer.link = Mock()
        peer.worker = Mock()
        peer.worker.is_alive.return_value = True
        self.assertFalse(peer.stop_worker())
        self.assertFalse(peer.stop_worker())  # teardown must not wait twice
        peer.worker.join.assert_called_once_with(timeout=5)
        peer.link.close.assert_called_once_with()
        self.assertTrue(peer.stop.is_set())
        self.assertEqual(peer.stats["workerStopTimeouts"], 1)
        log = tablet.MediaLog()
        log.observe(json.dumps(dict(peer.stats, session=1)))
        with redirect_stdout(StringIO()), self.assertRaises(RuntimeError):
            log.record([dict(cycle=1)], 1, False)
        self.assertEqual(log.sessions[0]["fixture"]["workerStopTimeouts"], 1)

    def test_short_pause_preserves_feedback_polling_and_only_runs_once(self):
        peer = self.sender()
        peer.pause_ms = 200
        now = [1.0]
        waits = []
        def tick(timeout):
            waits.append(timeout)
            now[0] += timeout
        peer.stop.wait = tick
        with patch.object(time, "perf_counter", side_effect=lambda: now[0]):
            for _ in range(30):
                delay = peer.pause_step()
                if delay is not None:
                    break
            self.assertAlmostEqual(delay, .2)
            self.assertEqual(peer.pause_step(), 0)
            self.assertLessEqual(max(waits), .01)
            self.assertFalse(peer.stats["pauseInterrupted"])
            self.assertEqual(peer.stats["pauseElapsedMs"], 200)

    def test_sender_pause_can_be_cancelled_by_worker_shutdown(self):
        peer = self.sender()
        waiting = threading.Event()
        wait = peer.stop.wait
        peer.stop.wait = lambda timeout: waiting.set() or wait(timeout)
        def sender():
            while not peer.stop.is_set() and peer.pause_step() is None:
                pass
            if peer.paused_at is not None:
                peer.finish_pause(True)
        worker = peer.worker = threading.Thread(target=sender)
        worker.start()
        try:
            self.assertTrue(waiting.wait(1))
        finally:
            peer.stop_worker()
        self.assertFalse(worker.is_alive())
        self.assertTrue(peer.stats["pauseInterrupted"])
        self.assertEqual(peer.stats["pauseAtFrame"], 180)
        self.assertEqual(peer.stats["pauseAtOffer"], 1)
