"""No client or networking. Exercise the closed-loop timing checks with synthetic ticks."""

import unittest

from resize_clock import Answer, counter, last_send, summarize


class Timing(unittest.TestCase):
    def setUp(self):
        self.log = (
            b"HU:WINDOW:1\r\n"
            b"HU:RESIZE_READ 1 15 16\r\n"
            b"HU:RESIZE_SWAP 0 1 20 0 0 0 0 0 0\r\n"
            b"HU:RESIZE_SWAP 1 2 208 1 81 82 8 160 162\r\n"
            b"HU:RESIZE_READ 2 204 206\r\n"
            b"HU:RESIZE_READ 3 390 398\r\n"
            b"HU:RESIZE_SWAP 2 3 405 0 0 0 2 399 400\r\n"
        )
        self.answers = [Answer(10, 12, (0, 0)), Answer(190, 200, (1, 7)), Answer(380, 391, (1, 8))]
        self.answers[1].rejected(1, 226)
        self.answers[2].rejected(1, 413)

    def report(self, log=None, total=2):
        return summarize(
            self.log if log is None else log,
            self.answers,
            {"rejectedPriorFeedback": total},
            10_000_000,
        )

    def test_read_can_precede_answer_write_return_and_emission_order_can_differ(self):
        a, b = self.report()
        self.assertEqual((a["offer"], a["writeUs"], a["firstOldUs"]), (2, 1, 2.6))
        self.assertEqual(a["audio"]["sent"], 1)
        self.assertEqual(a["video"]["interval"], "before-write")
        self.assertEqual(a["video"]["lastEndUs"], -3.8)
        self.assertEqual(b["video"]["interval"], "after-read")
        self.assertEqual(b["readUs"], -0.1)
        self.assertNotIn("lastEndUs", b["audio"])

    def test_overlapping_brackets_never_prove_relative_order(self):
        answer = self.answers[1]
        for start, stop in [(170, 190), (190, 191), (199, 200), (200, 201), (202, 204), (200, 210)]:
            with self.subTest(start=start, stop=stop):
                self.assertEqual(last_send(start, stop, answer, 204), "overlap")
        self.assertEqual(last_send(201, 203, answer, 204), "between-write-and-read")

    def test_invalid_events_and_truncated_generations_fail_closed(self):
        for broken in [
            b"",
            self.log + self.log,
            self.log.replace(b" 204 206", b" -204 206"),
            self.log.replace(b" 204 206", b" 204 other"),
            self.log.replace(b" 204 206", b" 204 203"),
            self.log.replace(b"READ 3", b"READ 2"),
            self.log.replace(b"208 1", b"205 1"),
            self.log.replace(b"0 0 0 2 399", b"0 3 0 2 399"),
            self.log.replace(b"8 160 162", b"8 162 160"),
            self.log.replace(b"2 399 400", b"2 399 407"),
            self.log.replace(b"1 81 82", b"1 1 82"),
        ]:
            with self.assertRaises(ValueError):
                self.report(broken)

    def test_all_completed_datagrams_must_be_accounted_for(self):
        with self.assertRaisesRegex(ValueError, "missing prior"):
            self.report(total=1)
        with self.assertRaisesRegex(ValueError, "feedback accounting"):
            self.report(self.log.replace(b"8 160", b"7 160"))
        self.answers[2].last = 370
        with self.assertRaisesRegex(ValueError, "observation order"):
            self.report()

    def test_host_counter_uses_nonzero_os_frequency(self):
        self.assertGreater(counter("QueryPerformanceFrequency"), 0)
        before = counter()
        self.assertGreaterEqual(counter(), before)
