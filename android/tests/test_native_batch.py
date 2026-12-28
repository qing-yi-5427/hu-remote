"""Offline checks for ordered upload accounting and report redaction."""

import json
from unittest import TestCase

if __package__:
    from . import mac_fixture as mac, native_batch as batch
else:
    import mac_fixture as mac
    import native_batch as batch


def sample(sizes=None, **changes):
    if sizes is None:
        sizes = batch.SIZES
    session = dict(
        authenticated=True, encrypted=True, closed=True, frames=4, downloads=[],
        clipboardToMac=0, clipboardFromMac=0, imageToMac=0, imageFromMac=0, finderCopies=0,
        batchUs=123456, uploads=[{"bytes": size, "name": "private", "matchesBatch": True} for size in sizes],
    )
    session.update(changes)
    return batch.audit(json.dumps(session))


class Audit(TestCase):
    def test_success_requires_all_32_sizes_in_order(self):
        self.assertEqual(sample(), dict(
            count=32, bytes=sum(range(4096, 4128)), ordered=True, exact=True, batchUs=123456,
            sessionOk=True, passed=True
        ))
        for sizes in (batch.SIZES[:16], batch.SIZES[:-1], batch.SIZES * 2, list(reversed(batch.SIZES)),
                      batch.SIZES[:-1] + [4126], [4096.0] + batch.SIZES[1:]):
            self.assertFalse(sample(sizes)["passed"])

    def test_unexpected_side_effects_or_failed_session_do_not_pass(self):
        for change in (dict(clipboardToMac=1), dict(finderCopies=1), dict(imageFromMac=1),
                       dict(downloads=[{"name": "private"}]), dict(closed=False), dict(authenticated=False),
                       dict(encrypted=False), dict(error="private"), dict(frames=0)):
            report = sample(**change)
            self.assertFalse(report["passed"])
            self.assertNotIn("private", str(report))

    def test_server_checks_all_bytes_names_and_order(self):
        for index in range(32):
            name = f"part-{index}.dat".encode()
            data = bytes((i + index) & 255 for i in range(4096 + index))
            self.assertTrue(mac.picked_item(index, name, data))
            self.assertFalse(mac.picked_item(index, name + b"x", data))
            self.assertFalse(mac.picked_item(index + 1, name, data))
            self.assertFalse(mac.picked_item(index, name, data[:-1] + bytes([data[-1] ^ 1])))
        self.assertFalse(sample(uploads=[dict(bytes=n) for n in batch.SIZES])["passed"])
        for value in (False, None, 0, -1, "1", 1.2):
            self.assertFalse(sample(batchUs=value)["passed"])

    def test_complete_in_memory_wire_and_unrelated_upload_shape(self):
        for corrupt in (False, True):
            peer = mac.Session(None, None, lambda: None)
            replies = []
            peer.send = replies.append
            for i, size in enumerate(batch.SIZES):
                data = bytes((i + n) & 255 for n in range(size))
                if corrupt and i == 17:
                    data = data[:-1] + bytes([data[-1] ^ 2])
                peer.transfer(mac.file_message(2, i + 1))
                for packet in mac.download(i + 1, f"part-{i}.dat".encode(), data):
                    peer.transfer(packet)
            self.assertEqual(len(replies), 32)
            peer.stats.update(frames=1, authenticated=True, encrypted=True, closed=True)
            report = batch.audit(json.dumps(peer.stats))
            self.assertEqual(report["passed"], not corrupt)
            if corrupt:
                self.assertNotIn("batchUs", peer.stats)
                self.assertEqual(peer.stats["uploads"][17], dict(bytes=4113, matchesFixture=False))

    def test_no_comparison_if_either_variant_failed(self):
        rows = [dict(variant="B", passed=True, batchUs=70), dict(variant="A", passed=True, batchUs=80)]
        self.assertEqual(batch.deltas(rows + rows[::-1]), [-10, -10])
        rows[0]["passed"] = False
        self.assertEqual(batch.deltas(rows), [None])
        with self.assertRaises(ValueError):
            batch.deltas([rows[0], rows[0]])

    def test_malformed_input_is_not_reported(self):
        for line in (b"\xff", b'["private"]', b'{"uploads": ["private"]}', b"private"):
            self.assertEqual(batch.audit(line), {"passed": False})
