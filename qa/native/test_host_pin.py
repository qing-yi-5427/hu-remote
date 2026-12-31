import argparse
import hashlib
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import host_pin


class HostPinTest(unittest.TestCase):
    def test_endpoint_name_matches_rust_including_ipv6_and_non_ascii(self):
        for host, name in [
            ("Mac.LoCAL.", "mac.local"),
            ("Écran.LOCAL", "Écran.local"),
            (" [0:0:0:0:0:0:0:1] ", "::1"),
            ("[::ffff:c000:201]", "::ffff:192.0.2.1"),
            ("FE80::1%2", "fe80::1%2"),
        ]:
            expected = hashlib.sha256(f"{name}\n5900".encode()).hexdigest()
            self.assertEqual(host_pin.record(host, 5900).name, expected)
        self.assertNotEqual(host_pin.record("mac", 22), host_pin.record("mac", 22, ssh=True))

    def test_private_candidate_only_with_a_local_host(self):
        for value in ("10.8.0.9", "172.31.255.2", "192.168.0.8"):
            self.assertEqual(host_pin.discovery_ip(value), value)
        for value in ("127.0.0.1", "::1", "localhost", "172.32.0.4", "192.0.2.1", "224.0.0.1"):
            with self.assertRaises(argparse.ArgumentTypeError):
                host_pin.discovery_ip(value)
        parser = Mock()
        host_pin.check_hint(parser, None, None)
        host_pin.check_hint(parser, "mac.local.", "10.0.0.1")
        parser.error.assert_not_called()
        host_pin.check_hint(parser, "mac.local.example", "10.0.0.1")
        parser.error.assert_called_once()

    def test_candidate_cannot_replace_a_missing_or_malformed_pin(self):
        with (
            tempfile.TemporaryDirectory() as source,
            tempfile.TemporaryDirectory() as output,
            patch.dict(os.environ, LOCALAPPDATA=source),
        ):
            path = Path(source) / host_pin.record("10.0.0.1", 5900)
            path.parent.mkdir(parents=True)
            path.write_bytes(bytes(32))
            with self.assertRaises(ValueError):
                host_pin.stage(output, "mac.local", 5900)
            rel = host_pin.record("mac.local", 5900)
            for size in (0, 31, 33):
                (Path(source) / rel).write_bytes(bytes(size))
                with self.assertRaises(ValueError):
                    host_pin.stage(output, "mac.local", 5900)
            self.assertFalse(any(Path(output).iterdir()))
            sentinel = bytes(range(32))
            (Path(source) / rel).write_bytes(sentinel)
            host_pin.stage(output, "mac.local", 5900)
            self.assertEqual((Path(output) / rel).read_bytes(), sentinel)
            with self.assertRaises(FileExistsError):
                host_pin.stage(output, "mac.local", 5900)
            with self.assertRaises(ValueError):
                host_pin.stage(output, "mac.local", 22, ssh=True)


if __name__ == "__main__":
    unittest.main()
