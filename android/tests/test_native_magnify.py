"""Synthetic Apple gesture stream. No network, desktop, or credentials."""
import io
import struct
import sys
import unittest
from unittest.mock import patch

if __package__:
    from . import mac_fixture as peer
else:
    import mac_fixture as peer


def marker(kind, source=6):
    return struct.pack(">BBHHHIHH", 23, 0, 12, 1, kind, source, 480, 300)


def magnify(phase, amount=0.0, x=480):
    return struct.pack(">BBHHHdHHQQ", 23, 0, 32, 2, 3, amount, x, 300, phase, 4)


class NativeMagnify(unittest.TestCase):
    def test_gesture_capability_is_opt_in(self):
        for flag in ([], ["--native-pinch"]):
            with patch.object(sys, "argv", ["fixture", *flag]), patch.object(peer, "serve") as serve:
                peer.main()
                self.assertIs(serve.call_args.args[-1], bool(flag))

    def session(self):
        session = peer.Session(None, None, lambda: None)
        session.native_pinch = True
        return session

    def test_concatenated_messages_and_fractional_scale(self):
        session = self.session()
        stream = io.BytesIO(marker(1) + magnify(1) + magnify(2, .125) +
                            magnify(2, -.25) + magnify(4) + marker(2))
        for _ in range(6):
            session.dispatch(peer.client_message(stream.read))
        self.assertEqual(stream.read(), b"")
        self.assertEqual(session.stats["pinch"], dict(series=1, began=1, changed=2, ended=1,
                         cancelled=0, closed=1, factor=.84375, samples=2))
        self.assertEqual(session.stats["keys"] + session.stats["vertical"], 0)
        self.assertIsNone(session.pinch_stage)

    def test_abort_then_next_contact(self):
        session = self.session()
        for packet in (marker(1), magnify(1), magnify(2, .03), magnify(8), marker(2),
                       marker(1), magnify(1), magnify(2, -.01), magnify(4), marker(2)):
            session.dispatch(packet)
        metrics = session.stats["pinch"]
        self.assertEqual((metrics["closed"], metrics["cancelled"], metrics["factor"]), (2, 1, .99))

    def test_wrong_source_anchors_phases_and_invalid_factors_are_rejected(self):
        for packets in [(magnify(1),), (marker(1, 3),), (marker(1), marker(1)),
                        (marker(1), magnify(2, .2)), (marker(1), magnify(1), marker(2)),
                        (marker(1), magnify(1), magnify(2, .2, 481)),
                        (marker(1), magnify(1), magnify(2, -1)),
                        (marker(1), magnify(1), magnify(2, float("nan"))),
                        (marker(1), magnify(1), magnify(4, .3))]:
            with self.subTest(packets=packets), self.assertRaises(peer.ProtocolError):
                session = self.session()
                for packet in packets:
                    session.dispatch(packet)
