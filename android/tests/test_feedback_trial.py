"""The diagnostic must not relax the original resize verdict."""

import json
from unittest import TestCase
from unittest.mock import Mock, patch

if __package__:
    from . import clock_summary as clock, native_resize, resize_summary, tablet
else:
    import clock_summary as clock
    import native_resize
    import resize_summary
    import tablet


def sample():
    epochs = [
        0, 1, 10, 11, 12, 13, 0, 0, 0, 0, 0, 0,
        1, 2, 20, 21, 22, 23, 1, 16, 17, 4, 18, 19,
        2, 3, 30, 31, 32, 33, 0, 0, 0, 5, 26, 28,
    ]
    answers = [
        dict(offer=1, sendUs=7, valid=[0, 0], prior=[0, 0], rejectedOld=0),
        dict(offer=2, sendUs=10, valid=[1, 3], prior=[0, 1], rejectedOld=1, firstObservedUs=9, lastObservedUs=9),
        dict(offer=3, sendUs=8, valid=[1, 8], prior=[0, 0], rejectedOld=0),
    ]
    peer = dict(offers=3, rejectedPriorFeedback=1, rejectedAudioFeedback=0, rejectedVideoFeedback=1,
                rejectedFeedback=1, queuedAudioFeedback=0, queuedVideoFeedback=1, audioFeedback=1,
                videoFeedback=7, drainBeforeAnswer=True)
    return dict(diagnostic="guest-clock", emulator=True, eligible=False, complete=False, passed=False,
                observedChecksPassed=False, guestNs=epochs, timing=dict(handover=answers, androidUs=[0]),
                sample=peer, failures=native_resize.failures(peer))


def analyze(r):
    return clock.analyze(json.dumps(r).encode(), "A")


class ClockTests(TestCase):
    def test_match_two_channels_and_preserve_prior_rejection(self):
        report = sample()
        row = analyze(report)
        self.assertTrue(row["matched"])
        self.assertFalse(row["observedChecksPassed"])
        self.assertIn("feedback", row["failures"])
        video = row["epochs"][1]["video"]
        self.assertEqual((video["sent"], video["valid"], video["rejectedPrior"]), (4, 3, 1))
        self.assertEqual(video["interval"], "before-read")
        with self.assertRaises(ValueError):
            resize_summary.row(json.dumps(report).encode(), 1, timing=True)

    def test_missing_and_ambiguous_fixed_arrays_do_not_pass(self):
        line = "INSTRUMENTATION_STATUS: huFeedbackV1="
        values = sample()["guestNs"]
        status = line + "/".join(map(str, values))
        self.assertEqual(tablet.feedback_clock(status + "\r\n"), values)
        for invalid in ("", status + "\n" + status, status + "/1", status + "x",
                        line + "1/2", status.replace("0/", "9223372036854775808/", 1)):
            with self.assertRaises(RuntimeError):
                tablet.feedback_clock(invalid)

    def test_missing_clock_preserves_peer_and_partial_trace(self):
        report = sample()
        report.update(guestNs=[])
        row = analyze(report)
        self.assertFalse(row["matched"])
        self.assertEqual(row["peer"]["rejectedFeedback"], 1)
        self.assertEqual(row["hostTrace"]["offer2_rejectedOld"], 1)

    def test_generation_count_empty_and_time_reversals(self):
        for i, value in ((1, 3), (5, 7), (6, 2), (7, 9), (14, 9), (21, 3),
                         (22, 11), (23, 28), (28, 29), (35, -1), (13, True)):
            report = sample()
            report["guestNs"][i] = value
            with self.subTest(index=i):
                self.assertFalse(analyze(report)["matched"])

    def test_touching_boundaries_are_not_proof_of_an_early_send(self):
        self.assertEqual(clock.last_send(10, 20, 20, 30, 40), "overlap")
        self.assertEqual(clock.last_send(20, 21, 20, 30, 40), "overlap")
        self.assertEqual(clock.last_send(21, 29, 20, 30, 40), "after-read")
        self.assertEqual(clock.last_send(31, 36, 20, 30, 40), "after-dispatch")

    def test_unknown_failure_or_private_value_never_reaches_archive(self):
        report = sample()
        report["failures"].append("personal")
        result = analyze(report)
        self.assertFalse(result["matched"])
        self.assertNotIn("personal", json.dumps(result))

    def test_drain_and_historical_cutoff_count_the_same_packet_once(self):
        for drain in (False, True):
            link = Mock()
            link.feedback.return_value = [(1, b"valid")]
            rx = native_resize.resize
            peer = native_resize.ClockPeer(None, None, lambda: None, link, {rx.INITIAL: [], rx.TARGET: []},
                                           drain_before_answer=drain)
            peer.stats.update(offers=2, audioFeedback=12, videoFeedback=15)
            peer._prior = (lambda _: False, lambda p: p == b"valid")
            with patch.object(rx.hp.Session, "send"):
                peer.before_answer()
                peer.send(b"answer")
                if not drain:
                    peer.rejected_feedback(1, b"valid", True)
                peer.rejected_feedback(1, b"invalid", True)
            point = peer.stats["handover"][-1]
            self.assertEqual(point["valid"], [12, 15 + int(drain)])
            self.assertEqual(point["prior"], [0, int(not drain)])
            self.assertEqual(point["valid"][1] + point["prior"][1], 16)
            self.assertEqual(link.feedback.call_count, int(drain))
            self.assertNotIn("invalid", json.dumps(point))

    def test_isolated_slots_cannot_write_to_each_other(self):
        if __package__:
            from . import clock_build
        else:
            import clock_build
        first = clock_build.BASELINE
        second = clock_build.Slot("candidate")
        self.assertEqual(first.app, "top.qyvega.hu.nativeqa.resizeclock.debug")
        self.assertNotEqual(first.output, second.output)
        self.assertEqual(first.output.parent, second.output.parent)
        self.assertNotEqual(first.jni, second.jni)
        self.assertNotEqual(first.directory, second.directory)
        self.assertTrue(set(first.apks).isdisjoint(second.apks))
        for slot in (first, second):
            self.assertNotEqual(slot.output, clock_build.validation.BUILD)
            self.assertEqual(slot.jni.parent, slot.output)
            self.assertNotIn(slot.app, [tablet.NATIVE_PACKAGE, clock_build.PREVIEW])
        for bad in ("", "../candidate", "preview", "Candidate", None):
            with self.assertRaises(ValueError):
                clock_build.Slot(bad)

    def test_dedicated_runner_checks_the_selected_slot_before_use(self):
        def fake(*args):
            return {"ro.kernel.qemu": "1", "airplane-mode": "enabled", "wifi_on": "0",
                    "instrumentation": tablet.CLOCK_TARGETS["baseline"] +
                                       ".test/androidx.test.runner.AndroidJUnitRunner"}[args[-1]]

        with patch.object(tablet.Tablet, "run", side_effect=fake):
            slot = tablet.Tablet("emulator-5588", native=True, resize_clock="baseline")
            self.assertEqual(slot.package, tablet.CLOCK_TARGETS["baseline"])
            with self.assertRaises(RuntimeError):
                tablet.Tablet("emulator-5588", native=True, resize_clock="candidate")
            with self.assertRaises(ValueError):
                tablet.Tablet("emulator-5588", native=False, resize_clock="candidate")

    def test_comparison_separates_early_packets_from_unattributed_groups(self):
        if __package__:
            from . import clock_compare as compare
        else:
            import clock_compare as compare
        epoch = analyze(sample())["epochs"][1]
        result = compare.channel([epoch], "video")
        self.assertEqual(result["beforeRead"], 1)
        self.assertEqual(result["rejectedBoundedBeforeRead"], 1)
        self.assertEqual(result["minRejectedLeadNs"], 1)
        epoch["video"].update(lastBeginNs=21, lastEndNs=22, sent=6, rejectedPrior=3)
        result = compare.channel([epoch], "video")
        self.assertEqual(result["afterRead"], 1)
        self.assertEqual(result["rejectedWithLaterLastSend"], 3)
        self.assertEqual(result["rejectedBoundedBeforeRead"], 0)
        epoch["video"].update(lastBeginNs=20)
        result = compare.channel([epoch], "video")
        self.assertEqual(result["touchesRead"], 1)
        self.assertEqual(result["beforeRead"], 0)
        epoch["video"]["sent"] = 8
        with self.assertRaises(ValueError):
            compare.channel([epoch], "video")

    def test_comparison_rejects_different_media_and_wrong_direction(self):
        if __package__:
            from . import clock_compare as compare
        else:
            import clock_compare as compare
        original = {k: "a" * 64 for k in compare.CONSTANT}
        original["libhurelay.so"] = "b" * 64
        candidate = dict(original)
        candidate["libhurelay.so"] = "c" * 64
        candidate["media-full.bin"] = "d" * 64
        with self.assertRaises(ValueError):
            compare.compare(json.dumps(dict(protected={}, inputs=original)),
                            json.dumps(dict(protected={}, inputs=candidate)))
        with self.assertRaises(ValueError):
            list(compare.rows({"slot": "candidate"}, "baseline"))

    def test_recorded_comparison_preserves_both_verdicts_and_channel_bounds(self):
        from pathlib import Path
        if __package__:
            from . import clock_compare as compare
        else:
            import clock_compare as compare
        evidence = Path(__file__).parent / "results"
        first = (evidence / "avd-resize-clock-c811c89.json").read_bytes()
        second = (evidence / "avd-resize-clock-e9856a5.json").read_bytes()
        summary = compare.compare(first, second)
        self.assertEqual(json.dumps(summary, indent=2) + "\n",
                         (evidence / "avd-resize-clock-comparison.json").read_text(encoding="utf-8"))
        self.assertFalse(summary["eligible"])
        for version in ("baseline", "candidate"):
            for mode in ("A", "B"):
                result = summary[version][mode]
                self.assertEqual((result["attempts"], result["matched"], result["transitions"]), (8, 8, 16))
                self.assertEqual(sum(result["byRun"]), result["rejected"])
                video = result["video"]
                self.assertEqual(video["sent"], video["valid"] + video["rejectedPrior"])
        self.assertEqual(summary["baseline"]["B"]["video"]["rejectedWithLaterLastSend"], 3)
        self.assertEqual(summary["baseline"]["B"]["video"]["afterRead"], 1)
        self.assertEqual(summary["candidate"]["A"]["video"]["rejectedBoundedBeforeRead"], 6)
        self.assertEqual(summary["candidate"]["B"]["video"]["rejectedBoundedBeforeRead"], 1)
