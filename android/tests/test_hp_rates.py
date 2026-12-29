"""Run the HP sender against a deterministic local clock with no sockets or keys."""

import unittest
from unittest.mock import patch

if __package__:
    from . import hp_fixture as hp
else:
    import hp_fixture as hp


class Clock:
    def __init__(self):
        self.now = 0.0

    def perf_counter(self):
        # The real sender can observe a sub-microsecond wait for a deadline.
        self.now += 1e-7
        if self.now > 4:
            raise RuntimeError("sender did not finish")
        return self.now

    def perf_counter_ns(self):
        return round(self.now * 1e9)

    def sleep(self, delay):
        self.now += delay


class Link:
    @staticmethod
    def feedback():
        return ()

    @staticmethod
    def send(_channel, _packets):
        pass


class Channel:
    def __init__(self):
        self.units = []
        self.reports = []

    def sender_report(self, source, seconds, frequency):
        self.reports.append((source, seconds, frequency))
        return b"sr"

    def packet(self, source, timestamp, *_):
        self.units.append((source, timestamp))
        return b"test"


def sender(rate, with_reports):
    return hp.HighPerformance(
        None,
        None,
        lambda: None,
        Link(),
        (1920, 1080),
        {4: [[b"\x61\x80"]]},
        2,
        4,
        sender_reports=with_reports,
        video_hz=rate,
    )


class PacingTests(unittest.TestCase):
    def test_media_clocks_track_picture_rate_and_each_source(self):
        for rate in (30, 60, 90, 120, 144):
            for with_reports in (False, True):
                with self.subTest(hz=rate, reports=with_reports), patch.object(hp, "time", Clock()):
                    peer = sender(rate, with_reports)
                    audio, video = Channel(), Channel()
                    peer.feed([audio, video], 4, 0)
                    self.assertEqual(peer.stats["phase"], "media-complete")
                    self.assertEqual(peer.stats["frames"], 2 * rate)
                    self.assertEqual(audio.units, [(hp.AUDIO, n * 480) for n in range(200)])
                    clock = 24000 if with_reports else 90000
                    self.assertEqual(peer.stats["videoClockHz"], clock)
                    self.assertEqual(
                        video.units,
                        [
                            (hp.VIDEO + s, n * clock // rate)
                            for n in range(rate * 2)
                            for s in range(4)
                        ],
                    )
                    self.assertEqual(
                        audio.reports,
                        [(hp.AUDIO, i, 48000) for i in range(2)] if with_reports else [],
                    )
                    self.assertEqual(
                        video.reports,
                        [(hp.VIDEO + s, i, 24000) for i in range(2) for s in range(4)]
                        if with_reports
                        else [],
                    )
                    self.assertLessEqual(peer.stats["peakFrameSendGapUs"], 1e6 / rate + 2)
                    self.assertLessEqual(peer.stats["peakAudioSendGapUs"], 10002)

    def test_no_arbitrary_clock_rates(self):
        for bad in (None, True, 0, 60.0, 180):
            with self.assertRaisesRegex(hp.ProtocolError, "unsupported-video-rate"):
                sender(bad, False)


if __name__ == "__main__":
    unittest.main()
