import unittest

from hp_office_packet_loss import prove_motion
from hp_presented_office import summarize


class OfficePacketLossTests(unittest.TestCase):
    def test_capture_start_may_share_one_wgc_timestamp(self):
        events = [(0, 1000, 10, 8), (347, 1000, 11, 9), (9000, 2000, 12, 10)]
        self.assertTrue(prove_motion(events, 3))
        result = summarize({'visibleCaptures': events, 'seconds': 1}, 100000)
        self.assertEqual(result['observedPictures'], 3)
        self.assertEqual(result['picturesSharingCompositorTimestamp'], 1)
        self.assertEqual(result['updatesPerSecond'], 100)

    def test_accepts_forward_draw_counter_wrap(self):
        self.assertTrue(prove_motion([(0, 1000, 2, 65535), (10, 2000, 3, 0)], 2))

    def test_requires_forward_time_and_distinct_forward_draws(self):
        first = (0, 1000, 10, 8)
        for last in [(10, 1000, 11, 9), (10, 999, 11, 9), (10, 2000, 11, 7), (10, 2000, 11, 8)]:
            with self.subTest(last=last):
                self.assertFalse(prove_motion([first, last], 2))
