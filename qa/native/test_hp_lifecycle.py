import sys
import unittest


@unittest.skipUnless(sys.platform == "win32", "Windows process tree")
class StartupTests(unittest.TestCase):
    @staticmethod
    def standard():
        return {
            "samples": [
                {"rfb": False, "frame": False},
                {
                    "rfb": True,
                    "frame": True,
                    "retiring": False,
                    "outcome": "Standard",
                    "virtual_login": True,
                    "standard_fallback": True,
                },
            ],
            "connected_ms": 121,
            "first_ready_ms": 5238,
            "first_route": "standard-granted",
            "ended": False,
            "endings": [],
            "retries": 0,
        }, ["HU:HP_STANDARD", "HU:WORKER_RETIRED"]

    def test_standard_requires_authorized_frame_and_completed_teardown(self):
        from hp_lifecycle import inspect_window

        data, log = self.standard()
        self.assertEqual(inspect_window("auto-in-place", data, log)[1], [])
        for field in ("virtual_login", "standard_fallback", "frame", "retiring", "rfb", "outcome"):
            data, log = self.standard()
            del data["samples"][-1][field]
            self.assertTrue(inspect_window("auto-in-place", data, log)[1], field)
        data, log = self.standard()
        self.assertIn("media worker not retired", inspect_window("auto-in-place", data, log[:1])[1])

    def test_later_standard_picture_cannot_hide_an_early_console_picture(self):
        from hp_lifecycle import inspect_window

        data, log = self.standard()
        data["first_route"] = "rfb"
        self.assertIn("unexpected picture", inspect_window("auto-in-place", data, log)[1])
        data, log = self.standard()
        data["samples"][0]["rfb"] = True
        self.assertIn("unconfirmed framebuffer", inspect_window("auto-in-place", data, log)[1])
        data, log = self.standard()
        data["first_ready_ms"] = 120
        self.assertIn("premature picture", inspect_window("auto-in-place", data, log)[1])

    def test_timeout_requires_two_retirements_then_manual_mode(self):
        from hp_lifecycle import inspect_window

        data = {
            "samples": [{"rfb": False, "frame": False}],
            "connected_ms": 122,
            "ended": True,
            "retries": 1,
            "endings": [[10201, "interrupted"], [26304, "interrupted"]],
        }
        log = [
            "HU:HP_END:Some(StartupTimeout):Same",
            "HU:WORKER_RETIRED",
            "HU:HP_END:Some(StartupTimeout):TimedOut",
            "HU:MANUAL",
            "HU:WORKER_RETIRED",
        ]
        self.assertEqual(inspect_window("hevc-timeout", data, log)[1], [])
        for index in range(len(log)):
            self.assertTrue(inspect_window("hevc-timeout", data, log[:index] + log[index + 1 :])[1])
        data["first_ready_ms"] = 450
        self.assertTrue(inspect_window("hevc-timeout", data, log)[1])


if __name__ == "__main__":
    unittest.main()
