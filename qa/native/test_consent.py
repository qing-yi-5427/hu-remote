import sys
import unittest


@unittest.skipUnless(sys.platform == "win32", "Windows guest fixture")
class ConsentTests(unittest.TestCase):
    def test_grant_checks_request_mode_and_restricts_viewers(self):
        from consent import inspect

        events = ["WINDOW", "CONSENT", "APPROVED"]
        for case, scheme, mode in [
            ("observe", 31, 0),
            ("control", 32, 1),
            ("control-readonly", 32, 0),
        ]:
            stats = {
                "request": True,
                "scheme": scheme,
                "authenticated": True,
                "encrypted": True,
                "frames": 1,
                "markers": 1,
                "control": mode,
                "modes": [mode],
            }
            self.assertFalse(inspect(case, stats, events, True))
            for field, bad in (
                ("request", False),
                ("scheme", 63 - scheme),
                ("control", 1 - mode),
                ("modes", []),
                ("modes", [1 - mode, mode]),
                ("encrypted", False),
                ("virtualRequest", True),
                ("keys", 1),
                ("pointers", 1),
                ("clipboardToMac", 1),
                ("downloads", ["not-expected"]),
            ):
                self.assertTrue(inspect(case, {**stats, field: bad}, events, True), field)
            self.assertTrue(inspect(case, stats, events + ["LOGIN"], True))
            self.assertTrue(inspect(case, stats, ["WINDOW", "AUTHENTICATED"], False))

    def test_terminal_states_do_not_imply_approval(self):
        from consent import inspect

        denied = {"request": True, "scheme": 31}
        waiting = ["WINDOW", "CONSENT"]
        self.assertFalse(inspect("observe-denied", denied, [*waiting, "MANUAL"], True))
        self.assertFalse(inspect("observe-cancel", denied, waiting, True))
        self.assertTrue(inspect("observe-cancel", denied, [*waiting, "MANUAL"], True))
        self.assertTrue(inspect("observe-denied", {**denied, "frames": 1}, waiting, False))
        self.assertFalse(inspect("control-unsupported", {}, ["WINDOW", "MANUAL"], True))
        self.assertTrue(inspect("control-unsupported", denied, ["WINDOW", "MANUAL"], True))


if __name__ == "__main__":
    unittest.main()
