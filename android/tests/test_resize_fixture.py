"""Drive only the resize state machine. No sockets, keys or codecs are opened."""

import hashlib
import struct
import unittest
from unittest.mock import patch

if __package__:
    from . import native_resize, resize_fixture as resize
else:
    import native_resize
    import resize_fixture as resize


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

    def test_saved_original_introduction_before_extracting_display_info(self):
        # Same dimensions and ports as a byte comparison with fcec700.
        for size, digest in (
            (resize.INITIAL, "40f307f7afcbd5b71fb5e5af521ae0ccffba18e1ebf3c31727ff2d2c03342f69"),
            ((3840, 2160), "951d730e9216330727138d6f290df4f029276e3ffc47c667eec061737fae9e69"),
        ):
            payload = resize.hp.introduction(size, (62000, 62001))
            self.assertEqual(hashlib.sha256(payload).hexdigest(), digest)
