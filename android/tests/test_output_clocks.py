"""No-device checks for the optional, synthetic 48/24 kHz media clocks."""

import hmac
import os
import struct
import unittest

from hp_fixture import AUDIO, VIDEO, ClockedSender, Sender, aes_ctr, number
from tablet import android_counts, audio_start_failures, clock_failures, fixture_counts


class ClockTests(unittest.TestCase):
    def test_sender_reports_keep_per_source_counts_and_a_shared_epoch(self):
        material = os.urandom(92)
        sender = ClockedSender(material)
        reference = Sender(material)
        for ssrc, rate in ((AUDIO, 48_000), (VIDEO, 24_000), (VIDEO + 1, 24_000)):
            data = b"fixture"
            packet = sender.packet(ssrc, 0, 96, data)
            self.assertEqual(packet, reference.packet(ssrc, 0, 96, data))
            for seconds in range(2):
                packet = sender.sender_report(ssrc, seconds, rate)
                self.assertEqual(len(packet), 42)
                self.assertEqual(struct.unpack(">BBHI", packet[:8]), (128, 200, 6, ssrc))
                self.assertEqual(packet[-10:], hmac.digest(sender.control_auth, packet[:-10], "sha1")[:10])
                index = number(packet[-14:-10])
                self.assertEqual(index, 0x80000000 | sender.report_index)
                iv = sender.control_salt ^ (ssrc << 64) ^ (sender.report_index << 16)
                fields = aes_ctr(sender.control_key, iv, packet[8:-14])
                self.assertEqual(
                    struct.unpack(">5I", fields),
                    (ClockedSender.EPOCH + seconds, 0, seconds * rate, 1, len(data)),
                )

    def setUp(self):
        self.fixture = fixture_counts({"audioSenderReports": 8, "videoSenderReports": 8})
        self.sample = android_counts(
            {
                "audioSenderReports": 7,
                "videoSenderReports": 7,
                "correlatedAudio": 680,
                "correlatedVideo": 415,
                "stripes": 1,
                "rendererConfirmed": True,
                "renderer": "SurfaceView",
                "trackTimes": 107,
                "renderTimes": 83,
                "headTimes": 125,
                "avPairs": 75,
                "avSignedP50Ms": -11.2,
                "avP50Ms": 15.6,
                "avP95Ms": 42,
                "avP99Ms": 56,
                "avHeadPairs": 82,
                "avHeadP50Ms": 1,
                "avHeadP95Ms": 2,
                "avHeadP99Ms": 3,
                "notAllowed": 120,
            }
        )

    def test_clocks_and_timestamps_are_separate_claims(self):
        self.assertEqual(clock_failures(self.sample, self.fixture, True), [])
        self.assertNotIn("notAllowed", self.sample)
        for key in ("trackTimes", "renderTimes", "avPairs", "avP50Ms", "avP95Ms", "avP99Ms", "avSignedP50Ms"):
            changed = self.sample.copy()
            del changed[key]
            self.assertEqual(clock_failures(changed, self.fixture, False), [])
            self.assertTrue(clock_failures(changed, self.fixture, True))

    def test_each_source_must_send_and_accept_reports(self):
        for key in ("audioSenderReports", "videoSenderReports", "correlatedAudio", "correlatedVideo"):
            self.assertTrue(clock_failures({**self.sample, key: 0}, self.fixture, False))
        self.assertTrue(clock_failures(self.sample, {}, False))

    def test_reject_unconfirmed_reordered_and_estimated_only_output(self):
        for key, value in (
            ("stripes", 4),
            ("renderer", "TextureView"),
            ("rendererConfirmed", False),
            ("avP99Ms", 22),
            ("avPairs", 0),
            ("avPairs", 84),
            ("trackTimes", 0),
        ):
            self.assertTrue(clock_failures({**self.sample, key: value}, self.fixture, True))

    def audio_window(self, ms=60, count=1):
        return android_counts({
            **self.sample,
            "audioBaseMs": ms,
            "audioStartFrames": ms * 48,
            "audioTargetMs": ms,
            "audioExpandedMs": 0,
            "audioStartupTrimMs": 0,
            "audioDroppedSamples": 0,
            "audioUnderruns": 0,
            "audioErrors": 0,
            "audioConcealed": 0,
            "audioQueueDrops": 0,
            "audioRestarts": 0,
            "pcmSamples": 82 * count,
            "pcmExcluded": 0,
            "trackTimes": 107 * count,
            "renderTimes": 83 * count,
            "avPairs": 75 * count,
            **{f"{key}P{n}Ms": n for key in ("pcmQueue", "pcmDevice", "pcmTotal") for n in (50, 95, 99)},
        })

    def test_start_threshold_requires_actual_playback_and_fresh_samples_per_window(self):
        for ms in (40, 60, 80, 100):
            first, second = self.audio_window(ms), self.audio_window(ms, 2)
            self.assertEqual(audio_start_failures({"windows": [first, second]}, self.fixture, ms), [])
            for key in ("avPairs", "pcmSamples"):
                stale = {**second, key: first[key]}
                self.assertTrue(audio_start_failures({"windows": [first, stale]}, self.fixture, ms))
        self.assertTrue(audio_start_failures({}, self.fixture, 40))

    def test_never_count_a_shorter_reserve_at_the_expense_of_output_integrity(self):
        for key, bad in (
            ("audioBaseMs", 40), ("audioStartFrames", 4800), ("audioTargetMs", 20),
            ("audioUnderruns", 1), ("audioQueueDrops", 1), ("audioDroppedSamples", 480),
            ("audioStartupTrimMs", 10), ("audioErrors", 1), ("audioConcealed", 1),
            ("audioRestarts", 1), ("pcmExcluded", 1), ("pcmQueueP50Ms", -1),
            ("pcmDeviceP95Ms", 100), ("pcmTotalP99Ms", 10), ("trackTimes", 0),
        ):
            with self.subTest(key=key):
                windows = [{**self.audio_window(), key: bad}]
                self.assertTrue(audio_start_failures({"windows": windows}, self.fixture, 60))
