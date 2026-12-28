import sys
import unittest
from unittest.mock import Mock

from hp_clicks.markers import AdaptiveStream, pattern, verify
from submissions import inspect_rows


def rows(frame_times):
    return [(stamp, *range(frame * 4 + 1, frame * 4 + 5)) for frame, stamp in frame_times]


def measured(events=None, submissions=None):
    pressed = {
        "expected": 2,
        "target_class": "test",
        "posted_ns": [2600, 6000],
        "down_ns": [3200, 6500],
        "up_ns": [3400, 6600],
        "latch_ns": [1000, 3000, 5000, 7000, 9000],
        "markers": [0, 0, 1, 2, 2],
    }
    if events:
        pressed.update(events)
    times = [(0, 2500), (1, 4300), (2, 6400), (2, 7800), (3, 8600), (4, 10500)]
    return inspect_rows(
        rows(submissions or times),
        [2000, 4000, 6000, 8000, 10000],
        4,
        1_000_000_000,
        500,
        clicks=(pressed, 2),
    )


class ClickTest(unittest.TestCase):
    def test_every_marker_and_guard_rejects_corruption(self):
        seen = set()
        for n in range(128):
            frame = bytes(255 * x for x in pattern(n))
            seen.add(frame)
            verify(frame, n)
            with self.assertRaises(ValueError):
                verify(frame, n + 1)
            for index in range(32):
                bad = bytearray(frame)
                bad[index] ^= 255
                with self.assertRaises(ValueError):
                    verify(bad, n)
        self.assertEqual(len(seen), 128)

    def test_stripes_are_latched_before_packetization_even_at_wrap(self):
        timeline = Mock()
        timeline.latch.side_effect = [0, 127, 128, 129]
        stream = AdaptiveStream(list(range(128)), timeline)
        for marker in (0, 127, 0, 1):
            self.assertEqual([stream[stream.index % len(stream)] for _ in range(4)], [marker] * 4)
        with self.assertRaises(ValueError):
            _ = stream[0]

    def test_click_to_first_exact_response_counts_repaint_once(self):
        result = measured()
        self.assertEqual(result["click_errors"], [])
        self.assertEqual(result["repeated"], 1)
        self.assertEqual(result["clicks"]["matched"], 2)
        elapsed = result["clicks"]["intervals_ms"]
        self.assertEqual(elapsed["posted_to_submit"]["max"], 0.0038)
        self.assertEqual(elapsed["posted_to_submit"]["min"], 0.0026)
        self.assertEqual(elapsed["posted_to_peer"]["max"], 0.0006)
        self.assertEqual(elapsed["latch_to_send"]["min"], 0.001)

    def test_missing_first_response_cannot_be_replaced_by_a_later_repeat(self):
        result = measured(submissions=[(0, 2400), (1, 4300), (2, 6400), (4, 10500)])
        self.assertIn("first response frame not submitted", result["click_errors"])
        self.assertEqual(result["clicks"]["matched"], 1)
        self.assertEqual(result["missing"], 1)

    def test_missing_early_click_cannot_shift_later_latency_distributions(self):
        result = measured({"down_ns": [6500], "up_ns": [6600], "markers": [0, 0, 0, 1, 1]})
        self.assertIn("incomplete press or release sequence", result["click_errors"])
        self.assertEqual(result["clicks"]["matched"], 1)
        self.assertTrue(all(q is None for q in result["clicks"]["intervals_ms"].values()))

    def test_fails_on_stale_markers_bad_order_or_missing_edges(self):
        for k, bad in (
            ("expected", 1),
            ("target_class", None),
            ("errors", ["fault"]),
            ("up_ns", [4000]),
            ("down_ns", [3200]),
            ("posted_ns", [3400, 6600]),
            ("up_ns", [6700, 7000]),
            ("markers", [0, 1, 1, 2, 2]),
            ("markers", [0, 0, 0, 2, 2]),
            ("markers", [0, 0, 1, 1, 2]),
            ("markers", [0, 0, 1, 2]),
            ("latch_ns", [1000, 3000, 5000, 6500, 7800]),
        ):
            with self.subTest(field=k):
                self.assertTrue(measured({k: bad})["click_errors"])

    @unittest.skipUnless(sys.platform == "win32", "Windows private desktop")
    def test_window_messages_have_one_focus_pair_only_on_the_native_target(self):
        from unittest.mock import patch

        from hp_clicks import driver

        con = driver.con
        groups = []
        for build, hwnd in [("native", 40), ("reference", 41)]:
            with patch.object(driver, "gui") as gui, patch.object(driver, "validate") as verify:
                gui.GetClientRect.return_value = (0, 0, 720, 480)
                clicks = driver.Clicks(2, build, 60)
                for i in range(2):
                    clicks.post("group", 72, 40, hwnd, i)
                self.assertEqual(verify.call_count, 2)
                self.assertEqual(len(clicks.data["posted_ns"]), 2)
                messages = [x.args for x in gui.PostMessage.call_args_list]
                self.assertTrue(all(x[0] == hwnd for x in messages))
                if build == "native":
                    self.assertEqual(
                        [x[1] for x in messages[:2]], [con.WM_NCACTIVATE, con.WM_SETFOCUS]
                    )
                    messages = messages[2:]
                self.assertEqual(
                    [x[1] for x in messages],
                    [con.WM_MOUSEMOVE, con.WM_LBUTTONDOWN, con.WM_LBUTTONUP] * 2,
                )
                self.assertEqual(messages[3][-1], messages[0][-1] + 1)
                groups.append([x[1:] for x in messages])
                gui.PostMessage.reset_mock()
                verify.side_effect = ValueError
                with self.assertRaises(ValueError):
                    clicks.post("group", 72, 40, hwnd, 0)
                gui.PostMessage.assert_not_called()
        self.assertEqual(groups[0], groups[1])

    @unittest.skipUnless(sys.platform == "win32", "Windows private desktop")
    def test_refuse_unrelated_windows_and_unverified_children(self):
        from unittest.mock import patch

        from hp_clicks import driver

        with (
            patch.object(driver, "gui") as gui,
            patch.object(driver, "job") as job,
            patch.object(driver, "process") as process,
        ):
            job.QueryInformationJobObject.return_value = [72, 73]
            process.GetWindowThreadProcessId.side_effect = lambda hwnd: (1, hwnd + 32)
            gui.IsWindow.return_value = gui.IsWindowVisible.return_value = True
            gui.IsChild.return_value = True
            driver.validate("group", 72, 40, 41)
            for pid, root, target in ((72, 40, 42), (74, 42, 42), (72, 41, 41)):
                with self.assertRaises(ValueError):
                    driver.validate("group", pid, root, target)
            gui.IsChild.return_value = False
            with self.assertRaises(ValueError):
                driver.validate("group", 72, 40, 41)
            gui.PostMessage.assert_not_called()


if __name__ == "__main__":
    unittest.main()
