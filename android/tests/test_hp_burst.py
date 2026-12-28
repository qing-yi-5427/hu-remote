"""Verify the optional bridge pacing without packets, credentials or wall-clock waits."""

import unittest
from unittest.mock import patch

if __package__:
    from . import hp_fixture as hp
    from .test_hp_rates import Channel, Clock, Link
else:
    import hp_fixture as hp
    from test_hp_rates import Channel, Clock, Link


class Recorder(Link):
    def __init__(self):
        self.frames = []
        self.audio = []

    def send(self, channel, packets):
        if channel:
            self.frames.append((hp.time.now, tuple(packets)))
        else:
            self.audio.append(hp.time.now)


def replay(budget, count, rate=60):
    link = Recorder()
    audio, video = Channel(), Channel()
    with patch.object(hp, "time", Clock()):
        peer = hp.HighPerformance(
            None, None, lambda: None, link, (1920, 1080), {1: [[b"\x61\x80"]]}, 2, 1,
            video_burst_us=budget, video_hz=rate,
        )
        peer.pack = lambda *_: [b"a"] * count
        peer.feed([audio, video], 1, 0)
    return peer.stats, link, video.units


class Pacing(unittest.TestCase):
    def test_small_picture_and_unpaced_path(self):
        for budget, size in ((0, 145), (6000, 1)):
            result, link, _ = replay(budget, size)
            self.assertEqual(result["frames"], 120)
            self.assertEqual(len(link.frames), 120)
            self.assertEqual(result.get("videoBurstUs", 0), budget)
            self.assertTrue(all(len(packets) == size for _, packets in link.frames))

    def test_split_transport_preserves_contents_audio_and_last_packet_deadlines(self):
        reference, before, stamps = replay(0, 91)
        result, after, next_stamps = replay(8000, 91)
        self.assertEqual(stamps, next_stamps)
        self.assertEqual(result["videoBurstGroups"], 6 * 120)
        for key in ("frames", "videoBytes", "videoPackets", "audioPackets"):
            self.assertEqual(result[key], reference[key])
        for index in range(120):
            start, end = after.frames[index * 6][0], after.frames[index * 6 + 5][0]
            self.assertAlmostEqual(end - start, 0.008, places=5)
            self.assertAlmostEqual(before.frames[index][0], end, places=5)
        for first, second in zip(before.audio, after.audio, strict=True):
            self.assertAlmostEqual(first, second, places=5)
        self.assertLessEqual(abs(reference["peakFrameSendGapUs"] - result["peakFrameSendGapUs"]), 2)
        self.assertLessEqual(abs(reference["peakAudioSendGapUs"] - result["peakAudioSendGapUs"]), 2)

    def test_group_order_and_boundary(self):
        for n in (1, 16, 17, 192, 800):
            data = list(range(n))
            groups = hp.video_batches(data, 1.0, 6000)
            self.assertEqual([p for _, chunk in groups for p in chunk], data)
            self.assertEqual(groups[-1][0], 1.0)
            self.assertLessEqual(len(groups), 12)
        for rate, budget in ((60, -1), (60, 12001), (120, 9000)):
            with self.assertRaises(hp.ProtocolError):
                replay(budget, 30, rate)
