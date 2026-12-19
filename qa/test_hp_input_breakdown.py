import unittest

from hp_input_breakdown import distribution, summarize


def full_frame():
    return [60, 45, .1, 2, .1, .02, 44.7, .01, .2, 3.4, 2, 0, 2,
            48, 47, -3, 0, 3, 7, 10, 1, 4, 8, 11, 3, 11, 0, 1, 15, 0, 32,
            24000, 400, 6000, 6000, 6000, 6000, 1, 18, 1]


class BreakdownTests(unittest.TestCase):
    def test_median_and_nearest_rank(self):
        summary = distribution(range(1, 21))
        self.assertEqual((summary["median"], summary["p95"]), (10.5, 19))

    def test_overlapping_stages(self):
        result = summarize([full_frame()])
        self.assertEqual(result["local_combined"]["median"], .3)
        self.assertEqual(result["cursor_to_first_packet_js"]["median"], 27)
        self.assertEqual(result["first_to_present"]["median"], 15)
        self.assertEqual(result["initial_packets_to_last_byte"]["median"], 11)
        self.assertEqual(result["media_clock_after_receipt"], 1)

    def test_exclude_ambiguous_correlations_only(self):
        a, b = full_frame(), full_frame()
        a[3], a[39] = 3, 2
        b[4], b[38] = 9, 50
        result = summarize([a,b])
        self.assertIsNone(result["tcp_write_to_udp_receive"])
        self.assertIsNone(result["key_to_cursor_hidden"])
        self.assertEqual(result["key_to_present"]["n"], 2)

    def test_partial_capture(self):
        a = full_frame()
        a[28] = 8
        a[16:19] = a[20:23] = [None]*3
        result = summarize([a])
        self.assertEqual(result["full_frames"], 0)
        self.assertIsNone(result["initial_packets_to_last_byte"])

    def test_bad_row_is_rejected(self):
        for row in ([], [0]*40, [float("nan")]+full_frame()[1:]):
            with self.assertRaises(ValueError):
                summarize([row])


if __name__ == "__main__":
    unittest.main()
