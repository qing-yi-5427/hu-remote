"""Drive only the resize state machine. No sockets, keys or codecs are opened."""

import hashlib
import json
import struct
import unittest
from unittest.mock import Mock, patch

if __package__:
    from . import native_resize, resize_fixture as resize, resize_summary
else:
    import native_resize
    import resize_fixture as resize
    import resize_summary


def request(size=resize.TARGET):
    body = bytearray(196)
    struct.pack_into(">BBHHH", body, 0, 29, 0, 192, 1, 1)
    struct.pack_into(">H", body, 12, 184)
    struct.pack_into(">H4I", body, 166, 1, *size, *size)
    return bytes(body)


def key(down, symbol=resize.F8):
    return struct.pack(">BB2xI", 4, down, symbol)


def point(mask, x=640, y=360):
    return struct.pack(">BBHH", 5, mask, x, y)


def offer(peer, message):
    if message[0] != 28:
        return resize.hp.Session.dispatch(peer, message)
    stats = peer.stats
    stats["offerEvents"].append({"frames": stats["frames"]})
    stats["offers"] += 1
    stats["frames"] += 10


class ResizeFixtureTest(unittest.TestCase):
    def setUp(self):
        parent = patch.object(resize.hp.HighPerformance, "dispatch", offer)
        parent.start()
        self.addCleanup(parent.stop)
        peer = resize.ResizePeer(None, None, lambda: None, None, {resize.INITIAL: [1], resize.TARGET: [2]},
                                 require_drag=True, require_click=True)
        self.sent = []
        peer.send = self.sent.append
        peer.stats.update(authenticated=True, encrypted=True, virtualRequest=True, workerStopped=True,
                          audioFeedback=1, videoFeedback=2, closed=True)
        self.peer = peer
        peer.dispatch(b"\x1c")
        with patch.object(peer, "elapsed_ms", side_effect=[5, 805]):
            peer.dispatch(point(1))
            peer.dispatch(point(0))

    def first(self):
        peer = self.peer
        peer.dispatch(request())
        peer.dispatch(b"\x1c")
        self.assertTrue(peer.pending.is_set())
        self.assertEqual(peer.stats["offers"], 1)
        return peer

    def proceed(self, peer):
        peer.dispatch(key(1))
        self.assertEqual(peer.stats["offers"], 1)
        peer.dispatch(key(0))
        self.assertEqual(peer.stats["offers"], 2)
        self.assertEqual(peer.size, resize.INITIAL)
        self.assertFalse(self.sent)
        peer.dispatch(request())
        peer.dispatch(b"\x1c")
        self.assertEqual(self.sent, [resize.hp.update(resize.hp.display_info(resize.TARGET))])
        self.assertEqual(peer.streams, {1: [2]})
        self.assertTrue(peer.resized.is_set())
        peer.dispatch(point(1))
        peer.dispatch(point(0))
        self.assertTrue(peer.clicked.is_set())
        with patch.object(resize.hp.HighPerformance, "run"):
            peer.run()
        self.assertEqual(peer.stats["finalFrames"], 10)
        return resize.result(peer.stats)

    def test_redacted_run_rejects_silent_omissions_and_unknown_failure_text(self):
        sample = dict(self.proceed(self.first()), viewportWidth=2160, viewportHeight=1440,
                      arbitrary="private")
        report = dict(sample=sample, complete=True, emulator=True, passed=True, failures=[])
        def emit():
            return resize_summary.row(json.dumps(report).encode(), 1)

        self.assertNotIn("private", str(emit()))
        sample.update(rejectedFeedback=1, rejectedAudioFeedback=1)
        with self.assertRaises(ValueError):
            emit()
        report.update(failures=["feedback"], passed=False)
        self.assertEqual(emit()["issues"], "feedback")
        sample.update(rejectedPriorFeedback=2)
        with self.assertRaises(ValueError):
            emit()
        sample.update(rejectedPriorFeedback=1)
        report["failures"].append("private")
        with self.assertRaises(ValueError):
            emit()

    def test_pending_keyboard_unchanged_answer_and_retry(self):
        row = self.proceed(self.first())
        self.assertEqual(resize.failures(row), [])
        self.assertIn("initial-display", native_resize.failures(row))
        row.update(viewportWidth=2160, viewportHeight=1440)
        self.assertEqual(native_resize.failures(row), [])
        self.assertIn("initial-display", native_resize.failures(dict(row, viewportWidth=1302, viewportHeight=720)))
        self.assertIn("coordinates", native_resize.failures(dict(row, centerClick=False)))
        self.assertIn("scenario", native_resize.failures(dict(row, requireClick=False)))
        self.assertTrue(row["centerClick"])
        self.assertEqual(row["heldMs"], 800)
        self.assertNotIn("private", str(resize.result(dict(row, note="private"))))
        self.assertIn("click", resize.failures(dict(row, clickDown=0)))
        self.assertIn("drag", resize.failures(dict(row, heldMs=249)))
        self.assertIn("media", resize.failures(dict(row, unchangedFrames=0)))
        self.assertIn("teardown", resize.failures(dict(row, workerStopped=False)))
        self.assertIn("session", resize.failures(dict(row, error="private")))

    def test_wrong_key_and_mouse_during_reoffer_remain_failures(self):
        peer = self.first()
        peer.dispatch(key(1, 42))
        peer.dispatch(key(0, 42))
        peer.dispatch(point(4))
        peer.dispatch(point(0))
        self.assertEqual(peer.stats["offers"], 1)
        row = self.proceed(peer)
        self.assertEqual(row["otherKeys"], 2)
        self.assertEqual(row["pendingPointers"], 2)
        self.assertEqual(resize.failures(row), ["keyboard", "geometry"])

    def test_refuse_wrong_raster_scale_repeated_offer_and_premature_resize(self):
        peer = self.peer
        malformed = bytearray(request())
        struct.pack_into(">I", malformed, 176, 640)
        for message in (request()[:-1], malformed, request(resize.INITIAL), b"\x1c"):
            with self.assertRaises(resize.hp.ProtocolError):
                peer.dispatch(message)
        peer.dispatch(point(1))
        with self.assertRaises(resize.hp.ProtocolError):
            peer.dispatch(request())
        peer.dispatch(point(0))
        self.first()
        with self.assertRaises(resize.hp.ProtocolError):
            peer.dispatch(b"\x1c")

    def test_android_keeps_only_the_initial_virtual_request_dimensions(self):
        peer = native_resize.WindowPeer(None, None, lambda: None, None, {resize.INITIAL: [1], resize.TARGET: [2]})
        peer.virtual_request(request((2160, 1440)))
        row = peer.sample()
        self.assertEqual((row["viewportWidth"], row["viewportHeight"]), (2160, 1440))
        with self.assertRaises(resize.hp.ProtocolError):
            peer.virtual_request(request((2160, 1440)))

    def test_instrumentation_timeline_rejects_ambiguous_private_or_incomplete_text(self):
        parse = native_resize.tablet.resize_timeline
        status = "INSTRUMENTATION_STATUS: huResizeV1="
        full = status + "0/1/2/3/4/5/6/7/8\r\n"
        self.assertEqual(parse(full, failed=False), list(range(9)))
        self.assertEqual(parse(status + "0/1", failed=True), [0, 1])
        self.assertEqual(parse("private", failed=True), [])
        for malformed in [full + full, status + "0/2", status + "0/4/3/3/5/6/7/8/9", full + status + "private"]:
            with self.assertRaises(RuntimeError):
                parse(malformed, failed=False)

    def test_quiet_diagnostic_cannot_enter_the_normal_result_set(self):
        sample = dict(self.proceed(self.first()), viewportWidth=2160, viewportHeight=1440,
                      drainBeforeAnswer=True)
        trace = [dict(offer=i, sendUs=20, rejectedOld=0) for i in range(1, 4)]
        report = dict(sample=sample, complete=True, emulator=True, passed=False, failures=[],
                      eligible=False, observedChecksPassed=True, diagnostic="quiet40", quietUs=[40001, 40500],
                      timing=dict(handover=trace, androidUs=list(range(9))))

        def emit(**fields):
            raw = json.dumps(dict(report, **fields)).encode()
            return resize_summary.row(raw, 1, timing=True, quiet=True)

        self.assertEqual(emit()["passed"], 0)
        self.assertEqual(emit()["observedChecksPassed"], 1)
        self.assertEqual(emit()["androidF8Us"], 5)
        with self.assertRaises(ValueError):
            resize_summary.row(json.dumps(report).encode(), 1, timing=True)
        for change in [dict(passed=True), dict(eligible=True), dict(observedChecksPassed=False),
                       dict(quietUs=[40000]), dict(quietUs=[39999, 40500]),
                       dict(timing=dict(handover=trace, androidUs=list(range(9)), reason="private")),
                       dict(timing=dict(handover=trace, androidUs=list(range(8)))),
                       dict(timing=dict(handover=trace, androidUs=[0, 3, 2, 4, 5, 6, 7, 8, 9]))]:
            with self.assertRaises(ValueError):
                emit(**change)
        sample.update(rejectedFeedback=1, rejectedVideoFeedback=1)
        with self.assertRaises(ValueError):
            emit()
        self.assertEqual(emit(failures=["feedback"], observedChecksPassed=False)["issues"], "feedback")

    def test_quiet_delay_applies_only_to_subsequent_answers(self):
        peer = native_resize.QuietPeer(None, None, lambda: None, Mock(), {resize.INITIAL: [1], resize.TARGET: [2]},
                                       drain_before_answer=True)
        peer.link.feedback.return_value = []
        with patch.object(native_resize.time, "sleep") as pause, patch.object(
                native_resize.time, "monotonic_ns", side_effect=[1000, 40002000]):
            peer.before_answer()
            pause.assert_not_called()
            peer._prior = (lambda _: False, lambda _: False)
            peer.before_answer()
            pause.assert_called_once_with(.04)
        peer.link.feedback.assert_called_once()
        self.assertEqual(peer.stats["quietUs"], [40001])

    def test_trace_export_requires_consistent_old_counts_and_offsets(self):
        point = dict(offer=1, sendUs=45, rejectedOld=1, firstObservedUs=100, lastObservedUs=100, private="text")
        raw = dict(timing=dict(handover=[point]), sample=dict(offers=2, rejectedPriorFeedback=1), passed=False)
        clean = resize_summary.trace(raw)
        self.assertNotIn("text", str(clean))
        self.assertEqual(clean["offer1_sendUs"], 45)
        self.assertIsNone(clean["offer2_sendUs"])
        for values in (dict(rejectedOld=2), dict(sendUs="text"), dict(lastObservedUs=101),
                       dict(firstObservedUs=201), dict(offer=2), dict(firstObservedUs=False)):
            with self.assertRaises(ValueError):
                resize_summary.trace(dict(raw, timing=dict(handover=[dict(point, **values)])))

    def test_optional_trace_records_only_old_feedback_relative_to_the_answer(self):
        peer = native_resize.TimedPeer(None, None, lambda: None, None, {resize.INITIAL: [1], resize.TARGET: [2]})
        peer.stats["offers"] = 2
        peer._prior = (lambda _: False, lambda value: value == b"old")
        with patch.object(resize.hp.Session, "send") as send, patch.object(
                native_resize.time, "monotonic_ns", side_effect=[1000, 6000, 7000, 8000, 16000]):
            peer.send(b"other")
            peer.before_answer()
            peer.send(b"answer")
            peer.rejected_feedback(1, b"unknown", True)
            peer.rejected_feedback(1, b"old", True)
            peer.rejected_feedback(1, b"old", False)
            self.assertEqual(send.call_count, 2)
        self.assertEqual(peer.diagnostic()["handover"], [
            dict(offer=2, sendUs=5, rejectedOld=2, firstObservedUs=2, lastObservedUs=10)
        ])
        peer.stats["error"] = "private"
        self.assertEqual(peer.diagnostic()["reason"], "other")
        peer.stats["error"] = "resize-during-drag"
        self.assertEqual(peer.diagnostic()["reason"], "resize-during-drag")

    def test_only_one_preanswer_poll_with_verified_packets_and_no_silent_drops(self):
        peer = self.peer
        peer._prior = (lambda payload: payload == b"sound", lambda payload: payload == b"picture")
        peer.before_answer()  # The default never polls for the previous worker.
        peer.link = Mock()
        peer.link.feedback.return_value = [(0, b"sound"), (1, b"picture"), (0, b"picture")]
        peer.stats["drainBeforeAnswer"] = True
        peer.before_answer()
        peer.link.feedback.assert_called_once_with()
        row = resize.result(peer.stats)
        self.assertEqual(row["queuedVideoFeedback"], 1)
        self.assertEqual(row["queuedAudioFeedback"], 1)
        self.assertEqual(row["rejectedBeforeAnswer"], 1)
        self.assertEqual(row["rejectedFeedback"], 1)
        self.assertEqual(row["videoFeedback"], 2)
        self.assertEqual(row["audioFeedback"], 1)
        self.assertIn("feedback", resize.failures(row))

    def test_attribution_preserves_the_rejection_and_requires_the_same_channel(self):
        peer = self.peer
        peer._prior = (lambda payload: payload == b"audio", lambda payload: payload == b"video")
        for channel, packet, before in ((0, b"audio", True), (1, b"video", False),
                                        (1, b"audio", True), (0, b"unknown", True)):
            peer.stats["rejectedFeedback"] += 1
            peer.rejected_feedback(channel, packet, before)
        row = resize.result(peer.stats)
        self.assertEqual(row["rejectedPriorFeedback"], 2)
        self.assertEqual(row["rejectedPriorBeforeMedia"], 1)
        self.assertEqual(row["rejectedFeedback"], 4)
        self.assertIn("feedback", resize.failures(row))

    def test_saved_original_introduction_before_extracting_display_info(self):
        # Same dimensions and ports as a byte comparison with fcec700.
        for size, digest in (
            (resize.INITIAL, "40f307f7afcbd5b71fb5e5af521ae0ccffba18e1ebf3c31727ff2d2c03342f69"),
            ((3840, 2160), "951d730e9216330727138d6f290df4f029276e3ffc47c667eec061737fae9e69"),
        ):
            payload = resize.hp.introduction(size, (62000, 62001))
            self.assertEqual(hashlib.sha256(payload).hexdigest(), digest)
