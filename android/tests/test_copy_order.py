"""Verify synthetic clipboard transcripts without an emulator."""

from unittest import TestCase

if __package__:
    from . import copy_order
else:
    import copy_order


def transcript(rounds=1):
    events = [[0, "read", 0]]
    for n in range(1, rounds * 10 + 1):
        base = n * 4000
        events.extend([[base, "seed", n - 1], [base + 1900, "copy", n]])
        if n % 10 == 7:
            events.append([base + 1901, "notify", n])
        if n % 10 in (7, 8, 0):
            events.extend([[base + 1980, "local", n], [base + 2400, "read-local", n]])
        else:
            events.append([base + 2060, "read", n])
    return events


class CopyOrdering(TestCase):
    def test_wire_audit_requires_late_key_and_all_ten_branches_per_round(self):
        self.assertEqual(copy_order.audit(transcript(2), 2, True, True), [])
        self.assertIn("count", copy_order.audit(transcript(), 2, True, True))
        for kind in ("local", "read-local", "notify", "seed", "copy"):
            changed = transcript()
            changed.remove(next(event for event in changed if event[1] == kind))
            self.assertTrue(copy_order.audit(changed, 1, True, True))

    def test_outbound_local_clip_must_not_overtake_the_stalled_chord(self):
        events = transcript()
        local = next(event for event in events if event[1] == "local")
        events.remove(local)
        index = next(i for i, event in enumerate(events) if event[1:] == ["copy", 7])
        events.insert(index, [local[0] - 120, "local", 6])
        self.assertIn("local-order", copy_order.audit(events, 1))

    def test_missing_or_duplicated_writes_and_a_short_hold_never_pass(self):
        events = transcript()
        next(event for event in events if event[1:] == ["copy", 7])[0] -= 101
        self.assertIn("delay-unconfirmed", copy_order.audit(events, 1, True, True))
        self.assertEqual(copy_order.audit(events, 1), [])
        self.assertIn("local-order", copy_order.audit(events + [[50000, "local", 10]], 1))
        self.assertIn("unexpected-write", copy_order.audit(events + [[50000, "unknown", 10]], 1))
