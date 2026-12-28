"""Bounded synthetic provider and peer validation, without an AVD."""

import unittest

import large_exchange as large


class LargeExchangeTest(unittest.TestCase):
    def test_distinct_blocks_split_and_reassembled(self):
        source = large.Document()
        self.assertEqual(len(source), 134217728)
        self.assertEqual(source[0:4], bytes(4))
        self.assertEqual(source[32768:32772], bytes((1, 0, 0, 0)))
        self.assertEqual(source[32766:32772], source[32766:32768] + source[32768:32772])
        end = len(source)
        self.assertEqual(source[end - 32768 : end - 32764], bytes((255, 15, 0, 0)))
        self.assertEqual(source[end - 1 : end], large.PATTERN[-1:])
        for bad in (slice(-4, 1), slice(0, 131073), slice(1, 1), slice(end, end + 1)):
            with self.assertRaises(large.mac.ProtocolError):
                _ = source[bad]

    def test_missing_reordered_and_truncated_data_are_rejected(self):
        peer = large.Peer(None, None)
        peer.upload = {"job": 1, "name": b"native.dat", "length": large.LIMIT}
        chunk = large.mac.file_message(
            102, 1, large.mac.u32(32768) + peer.document[0:32768]
        )
        peer.transfer(chunk)
        self.assertEqual(peer.checked, 32768)
        for packet in (
            chunk,
            chunk[:-1],
            large.mac.file_message(104, 1),
            large.mac.file_message(1, 1),
            large.mac.file_message(102, 1, large.mac.u32(0)),
        ):
            with self.assertRaises(large.mac.ProtocolError):
                peer.transfer(packet)
        self.assertEqual(peer.checked, 32768)
        self.assertFalse(peer.passed())

    def test_only_numeric_schema_is_admitted(self):
        values = "/".join(map(str, range(1, 20)))
        parsed = large.parse(values)
        self.assertEqual(parsed["downloadMs"], 2)
        self.assertEqual(parsed["initial"]["pssKiB"], 6)
        self.assertEqual(parsed["saved"]["nativeAllocatedKiB"], 19)
        self.assertEqual(parsed["highWaterIncreaseKiB"], 12)
        for malformed in (
            values[:-3],
            values + "/20",
            values + "\n",
            values.replace("/9/", "/0/"),
        ):
            with self.assertRaises(ValueError):
                large.parse(malformed)
