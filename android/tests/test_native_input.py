import struct
from unittest import TestCase
from unittest.mock import Mock

if __package__:
    from . import native_input as ack
else:
    import native_input as ack


def edge(down, symbol=0xFFC5):
    return struct.pack(">BBHI", 4, down, 0, symbol)


class KeyAck(TestCase):
    def test_timing_schema_and_missing_samples(self):
        ack_only = "/".join(f"{i},0,0" for i in range(1, 129))
        self.assertEqual(
            ack.samples(ack_only, "ack")["ack"],
            {"p50Ms": 0.064, "p95Ms": 0.122, "p99Ms": 0.127},
        )
        visual = "/".join(["900,7000,2"] * 32)
        self.assertEqual(ack.samples(visual, "window")["window"]["p99Ms"], 7)
        for data, mode in (
            (ack_only, "window"),
            (visual, "ack"),
            (visual.replace("900,7000", "9000,10", 1), "window"),
            (visual.replace("900,", "=900,", 1), "window"),
            (visual.replace(",2", ",0", 1), "window"),
            (ack_only.replace(",0,0", ",1,0", 1), "ack"),
        ):
            with self.assertRaises(ack.native_upgrade.probe.ProbeError):
                ack.samples(data, mode)

    def test_launch_requires_ordered_milestones_and_readback(self):
        self.assertEqual(ack.samples("100,200,300,1100,1", "launch")["tapToEchoMs"], 1)
        for invalid in ("100,90,300,1100,1", "100,200,300,299,1", "100,200,300,1100,0", "100,200,300"):
            with self.assertRaises(ack.native_upgrade.probe.ProbeError):
                ack.samples(invalid, "launch")

    def test_ack_requires_both_verified_edges(self):
        sink = Mock()
        peer = ack.KeyboardPeer(None, None, sink, 2)
        with self.assertRaises(ack.mac.ProtocolError):
            peer.key_event(edge(1))
        peer.stats["encrypted"] = True
        for packet in (edge(0), edge(1, 32)):
            with self.assertRaises(ack.mac.ProtocolError):
                peer.key_event(packet)
        peer.key_event(edge(1))
        sink.sendall.assert_not_called()
        with self.assertRaises(ack.mac.ProtocolError):
            peer.key_event(edge(1))
        peer.key_event(edge(0))
        sink.sendall.assert_called_once_with(b"\0\1")
        peer.key_event(edge(1))
        peer.key_event(edge(0))
        sink.sendall.assert_called_with(b"\0\2")
        self.assertEqual(peer.stats["held"], 0)
        with self.assertRaises(ack.mac.ProtocolError):
            peer.key_event(edge(1))
