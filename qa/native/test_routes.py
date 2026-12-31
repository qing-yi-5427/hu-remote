import socket
import sys
import tempfile
import unittest
from unittest.mock import Mock


@unittest.skipUnless(sys.platform == "win32", "requires the Windows desktop harness")
class Routes(unittest.TestCase):
    def test_only_the_original_identity_can_be_recorded(self):
        from routes import pin, pin_matches

        with tempfile.TemporaryDirectory() as profile:
            main = Mock(spec=socket.socket)
            main.getsockname.return_value = ("::1", 5901, 0, 0)
            other = Mock(spec=socket.socket)
            other.getsockname.return_value = ("127.0.0.1", 5902)
            path = pin(profile, main)
            self.assertTrue(pin_matches(path, None))
            value = b"x" * 32
            self.assertFalse(pin_matches(path, value))
            path.parent.mkdir(parents=True)
            path.write_bytes(value)
            self.assertFalse(pin_matches(path, None))
            self.assertTrue(pin_matches(path, value))
            self.assertFalse(pin_matches(path, b"y" * 32))
            pin(profile, other).write_bytes(value)
            self.assertFalse(pin_matches(path, value))

    def test_cancel_before_banner_and_identity_failure_are_separate(self):
        from routes import native_window

        report = {"ended": True, "retries": 0, "endings": []}
        self.assertFalse(native_window("cancel-greeting", report))
        self.assertTrue(native_window("primary-identity", report))
        report["endings"] = [[123, "rejected"]]
        self.assertFalse(native_window("primary-identity", report))
        self.assertFalse(native_window("login-refused", report))
        for field, value in (
            ("connected_ms", 22),
            ("first_route", "rfb"),
            ("retries", 1),
            ("samples", [{"frame": True}]),
            ("endings", [[123, "dial-failed"]]),
        ):
            self.assertTrue(native_window("alternate-identity", {**report, field: value}))

    def test_require_a_live_native_picture_after_address_fallback(self):
        from routes import native_window

        good = {
            "ended": False,
            "retries": 0,
            "endings": [],
            "first_route": "rfb",
            "first_ready_ms": 900,
            "connected_ms": 820,
            "samples": [{"frame": True}],
        }
        for case in ("direct-v6", "alternate-v4", "alternate-v6"):
            self.assertFalse(native_window(case, good))
            self.assertTrue(native_window(case, dict(good, samples=[])))
            self.assertTrue(native_window(case, dict(good, first_ready_ms=None)))
            self.assertTrue(native_window(case, dict(good, first_route="video")))


if __name__ == "__main__":
    unittest.main()
