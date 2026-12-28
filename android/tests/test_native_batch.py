"""Offline checks for ordered upload accounting and report redaction."""

import json
from unittest import TestCase

if __package__:
    from . import native_batch as batch
else:
    import native_batch as batch


def sample(sizes=None, **changes):
    if sizes is None:
        sizes = batch.SIZES
    session = dict(
        authenticated=True, encrypted=True, closed=True, frames=4, downloads=[],
        clipboardToMac=0, clipboardFromMac=0, imageToMac=0, imageFromMac=0, finderCopies=0,
        uploads=[{"bytes": size, "name": "private"} for size in sizes],
    )
    session.update(changes)
    return batch.audit(json.dumps(session))


class Audit(TestCase):
    def test_success_requires_all_32_sizes_in_order(self):
        self.assertEqual(sample(), dict(
            count=32, bytes=sum(range(4096, 4128)), ordered=True, sessionOk=True, passed=True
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

    def test_malformed_input_is_not_reported(self):
        for line in (b"\xff", b'["private"]', b'{"uploads": ["private"]}', b"private"):
            self.assertEqual(batch.audit(line), {"passed": False})
