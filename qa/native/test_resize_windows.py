"""Acceptance logic only. Never creates a window or a media session."""

import struct
import unittest
from copy import deepcopy

from resize_windows import (
    BASELINE,
    KEY_GROUPS,
    TARGETS,
    Peer,
    TimedPeer,
    caption,
    event_point,
    verify,
)


class WindowsResize(unittest.TestCase):
    def setUp(self):
        self.row = {
            "build": "native",
            "sha256": "0" * 64,
            "dpi": 144,
            "errors": [],
            "launchModes": [[1920, 1080]],
            "requestModes": [[1280, 720], [1280, 720]],
            "target": "720p",
            "videoHz": 60,
            "motion": False,
            "step": 22,
            "exchange": False,
            "driver": {"phase": "complete", "bounds": [[1920, 1137], [1280, 777], [1302, 777]]},
            "process": {
                "events": ["WINDOW", "LOGIN", "AUTHENTICATED"],
                "web": False,
                "requested": True,
                "code": 0,
                "worker_failed": False,
                "timed_out": False,
                "forced": False,
                "children_left": 0,
            },
            "peer": {
                "authenticated": True,
                "encrypted": True,
                "virtualRequest": True,
                "requestCount": 2,
                "offers": 3,
                "retryAnswered": True,
                "initialFrames": 120,
                "unchangedFrames": 50,
                "finalFrames": 120,
                "videoFeedback": 200,
                "audioFeedback": 33,
                "rejectedFeedback": 0,
                "drainBeforeAnswer": False,
                "f8WhilePending": True,
                "keyDown": 1,
                "keyUp": 1,
                "otherKeys": 0,
                "held": 0,
                "pendingPointers": 0,
                "gestures": 0,
                "outOfBounds": 0,
                "buttons": 0,
                "otherButtons": 0,
                "requireDrag": True,
                "dragDown": 1,
                "dragUp": 1,
                "heldMs": 430,
                "requireClick": True,
                "clickDown": 1,
                "clickUp": 1,
                "centerClick": True,
                "clipboardToMac": 0,
                "clipboardFromMac": 0,
                "closed": True,
                "workerStopped": True,
                "workerStopTimeouts": 0,
            },
        }

    def test_unexpected_keys_are_only_counted_by_class_and_edge(self):
        peer = object.__new__(TimedPeer)
        peer.stats = {"otherKeys": 0, "keys": 0}
        peer.first_offer = None
        peer.extra_keys = dict.fromkeys(KEY_GROUPS, 0)
        for symbol, down in [(0xFFC5, 1), (0xFFE3, 0), (0xFF50, 1)]:
            peer.key_event(struct.pack(">BBHI", 4, down, 0, symbol))
        self.assertEqual(
            peer.extra_keys,
            dict(dict.fromkeys(KEY_GROUPS, 0), testDown=1, modifierUp=1, otherDown=1),
        )
        self.row["diagnosticKeys"] = peer.extra_keys
        self.assertIn("keyboard evidence", verify(self.row))
        self.row["peer"]["otherKeys"] = 3
        self.assertEqual(verify(self.row), ["keyboard"])
        peer.extra_keys["raw"] = 0
        self.assertIn("keyboard evidence", verify(self.row))

    def test_physical_caption_and_signed_screen_coordinates(self):
        self.assertEqual([caption(dpi) for dpi in [96, 120, 144, 168, 192]], [38, 48, 57, 67, 76])
        self.assertEqual(event_point(-2, -1), 0xFFFFFFFE)
        self.assertEqual(verify(self.row), [])

    def test_same_window_and_input_contract_for_webview_and_native(self):
        self.row.update(build="release", sha256=BASELINE)
        self.assertIn("runtime", verify(self.row))
        self.row["process"]["web"] = True
        self.assertEqual(verify(self.row), [])
        self.row.update(build="native")
        self.assertIn("baseline identity", verify(self.row))

    def test_rejection_of_unconfirmed_click_or_extra_request(self):
        for key, wrong in [
            ("pendingPointers", 1),
            ("gestures", 1),
            ("otherKeys", 1),
            ("heldMs", 220),
            ("requireDrag", False),
            ("requireClick", False),
            ("centerClick", False),
            ("requestCount", 3),
            ("unchangedFrames", 0),
            ("workerStopped", False),
            ("buttons", 1),
            ("keyDown", 2),
            ("clipboardFromMac", 1),
        ]:
            with self.subTest(key=key):
                row = deepcopy(self.row)
                row["peer"][key] = wrong
                self.assertTrue(verify(row))

    def test_feedback_must_be_valid_under_the_answer_in_effect(self):
        peer = self.row["peer"]
        peer.update(
            drainBeforeAnswer=True,
            queuedAudioFeedback=1,
            queuedVideoFeedback=6,
            rejectedBeforeAnswer=0,
        )
        self.assertEqual(verify(self.row), [])
        for key in (
            "rejectedFeedback",
            "rejectedPriorFeedback",
            "rejectedAudioFeedback",
            "rejectedVideoFeedback",
            "rejectedPriorBeforeMedia",
            "rejectedBeforeRestartMedia",
            "rejectedBeforeAnswer",
        ):
            with self.subTest(key=key):
                peer[key] = 1
                self.assertIn("feedback", verify(self.row))
                peer[key] = 0
        for key in ("queuedAudioFeedback", "queuedVideoFeedback", "rejectedBeforeAnswer"):
            row = deepcopy(self.row)
            del row["peer"][key]
            self.assertIn("queue evidence", verify(row))
        peer["drainBeforeAnswer"] = False
        self.assertIn("queue evidence", verify(self.row))

    def test_peer_checks_the_center_of_the_negotiated_surface(self):
        for mode, expected, rate in [("720p", (640, 360), 60), ("864p", (768, 432), 120)]:
            with self.subTest(mode=mode):
                target = TARGETS[mode]
                options = {} if mode == "720p" else {"target": target, "video_hz": rate}
                peer = Peer(
                    None,
                    None,
                    lambda: None,
                    None,
                    {(1920, 1080): [1], target: [2]},
                    require_click=True,
                    **options,
                )
                self.assertEqual(peer.stats["videoHz"], rate)
                self.assertEqual(peer.target_stream, [2])
                peer.stats.update(retryAnswered=True)
                peer.size = target
                for offset in (-1, 0):
                    for button in (1, 0):
                        peer.pointer(
                            struct.pack(">BBHH", 5, button, expected[0] + offset, expected[1])
                        )
                    self.assertEqual(peer.stats["centerClick"], offset == 0)
                self.assertTrue(peer.clicked.is_set())

    def test_aligned_surface_has_its_own_exact_boundaries(self):
        self.row.update(
            target="864p",
            videoHz=120,
            motion=True,
            requestModes=[[1536, 864], [1536, 864]],
        )
        self.assertIn("window bounds", verify(self.row))
        self.row["driver"]["bounds"] = [[1920, 1137], [1536, 921], [1558, 921]]
        self.assertFalse(verify(self.row))
        self.row["requestModes"][0][0] = 1538
        self.assertIn("requested size", verify(self.row))

    def test_even_css_step_still_requires_exact_bounds_and_exactly_two_requests(self):
        self.row.update(step=18)
        self.assertIn("window bounds", verify(self.row))
        self.row["driver"]["bounds"][2][0] = 1298
        self.assertFalse(verify(self.row))
        self.row["peer"]["requestCount"] = 3
        self.assertIn("resize-order", verify(self.row))

    def test_partial_traces_and_missing_phases_cannot_pass(self):
        for key, wrong in (
            ("requestModes", [[1280, 720]]),
            ("requestModes", [[1282, 720], [1280, 720]]),
            ("target", "custom"),
            ("motion", 1),
            ("videoHz", None),
            ("videoHz", 60.0),
            ("step", 0),
            ("step", 24),
            ("step", None),
        ):
            with self.subTest(key=key):
                self.assertTrue(verify(dict(self.row, **{key: wrong})))
        missing = deepcopy(self.row)
        del missing["peer"]["drainBeforeAnswer"]
        self.assertIn("queue evidence", verify(missing))
        for key, wrong in (("unchangedFrames", 23), ("finalFrames", 89)):
            row = deepcopy(self.row)
            row["peer"][key] = wrong
            self.assertIn("short video phase", verify(row))

    def test_restored_size_and_process_ownership_are_independent(self):
        self.row["launchModes"] = [[1680, 1024]]
        self.row["driver"]["bounds"].pop()
        self.row["process"].update(web=None, children_left=1)
        self.assertEqual(verify(self.row), ["launch mode", "runtime", "shutdown", "window bounds"])
