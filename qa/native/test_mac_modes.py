import hashlib
import io
import json
import unittest
from unittest.mock import Mock

from mac_modes import READ_MODES, check_modes, payload, sample


def trace():
    return [
        [
            i * 100,
            1,
            {
                "0": {
                    "Width": 1920,
                    "Height": 1080,
                    "PixelWidth": 3840,
                    "PixelHeight": 2160,
                    "RefreshRate": 60.0,
                }
            },
        ]
        for i in range(51)
    ]


class MacDisplayTests(unittest.TestCase):
    def test_transitions_are_distinct_from_refresh_and_offline_display(self):
        rows = trace()
        rows[1][2]["0"]["RefreshRate"] = 0.0
        rows[2][2] = {}
        result = check_modes(rows)
        self.assertTrue(result["unknown_refresh"])
        self.assertEqual(result["inactive_samples"], 1)
        self.assertEqual(len(result["modes"]), 4)
        self.assertEqual(result["modes"][2], {"at_ms": 200, "online": 1, "displays": {}})
        self.assertFalse(check_modes(trace())["unknown_refresh"])

    def test_unrelated_fields_invalid_sizes_or_large_gaps_are_not_modes(self):
        rows = trace()
        for key, bad in (
            ("Width", 0),
            ("Height", True),
            ("RefreshRate", -1),
            ("RefreshRate", float("nan")),
            ("serial", "not a mode"),
        ):
            with self.subTest(key=key), self.assertRaises(ValueError):
                rows = trace()
                rows[1][2]["0"][key] = bad
                check_modes(rows)
        for stamp, online in [(0, 1), (50, 0), (float("inf"), 1)]:
            rows = trace()
            rows[1][:2] = [stamp, online]
            with self.assertRaises(ValueError):
                check_modes(rows)
        rows = trace()
        for row in rows[10:]:
            row[0] += 350
        with self.assertRaises(ValueError):
            check_modes(rows)

    def test_ssh_identity_is_checked_before_loading_the_account(self):
        link, account = Mock(), Mock()
        link.get_remote_server_key.return_value.asbytes.return_value = b"public fixture"
        with self.assertRaises(ValueError):
            sample(link, bytes(32), account)
        account.read_text.assert_not_called()
        link.auth_password.assert_not_called()
        link.open_session.assert_not_called()

    def test_sends_only_the_existing_mode_reader_and_closes_stdin(self):
        link, account, channel = Mock(), Mock(), Mock()
        link.get_remote_server_key.return_value.asbytes.return_value = b"public fixture"
        link.open_session.return_value = channel
        channel.makefile.return_value = io.BytesIO(json.dumps(trace()).encode("utf8"))
        channel.recv_exit_status.return_value = 0
        account.read_text.return_value = "test-user\nfixture-only"
        result = sample(link, hashlib.sha256(b"public fixture").digest(), account)
        self.assertEqual(result["samples"], 51)
        channel.exec_command.assert_called_once_with(READ_MODES)
        channel.sendall.assert_called_once_with(payload())
        self.assertNotIn(b"fixture-only", payload())
        self.assertNotIn(b"test-user", payload())
        channel.shutdown_write.assert_called_once()
        channel.close.assert_called_once()


if __name__ == "__main__":
    unittest.main()
