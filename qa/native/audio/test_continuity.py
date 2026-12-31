import unittest

from continuity import incidents, validate


def timeline():
    rows = []
    summary = {
        "schema": 1, "complete": True, "rows": 16_391, "prefix_rows": 16_384,
        "windows": 1, "triggers": 2, "omitted_triggers": 0, "incident_rows": 5,
        "authorized_audio": 50, "device_events": 40, "played": 800, "rendered": 1000,
        "rescued": 1, "expired": 1, "waits": 2,
    }
    for i, kind in enumerate("ARTAR", 1):
        rows.append({
            "kind": kind, "at_us": i * 10_000, "reference_us": i * 10_000 - 1500,
            "reason": [0, 0, 3, 0, 4][i - 1],
            "window": 1, "sequence": summary["rows"] - 5 + i,
            "revision": 2, "padding": 0 if i == 5 else 96,
            "queued": 0, "reserve": 4800,
        })
    return summary, rows


class Continuity(unittest.TestCase):
    def test_combined_deadline_and_dryness(self):
        summary, rows = timeline()
        first, last = validate(summary, [None] * 16_384, rows)
        self.assertEqual(first["reasons"], ["underflow", "deadline"])
        self.assertEqual(first["last_input_us_ago"], 21_500)
        self.assertEqual(first["next_input_in_us"], 8_500)
        self.assertEqual(first["next_dispatch_delay_us"], 1_500)
        self.assertEqual(first["since_previous_event_us"], 10_000)
        self.assertEqual(last["reasons"], ["zero_padding"])
        self.assertIsNone(last["next_input_in_us"])

    def test_no_correlation_between_generations(self):
        summary, rows = timeline()
        rows[0]["revision"] = 1
        rows[3]["revision"] = 3
        first, _ = incidents(summary, rows)
        self.assertIsNone(first["last_input_us_ago"])
        self.assertIsNone(first["next_input_in_us"])

    def test_incomplete_or_damaged_evidence_is_rejected(self):
        summary, rows = timeline()
        prefix = [None] * 16_384
        for k, value in [("complete", False), ("schema", 0), ("authorized_audio", 0),
                         ("device_events", 0), ("incident_rows", 2), ("prefix_rows", 5),
                         ("played", 9000), ("triggers", 1), ("windows", 33)]:
            with self.assertRaises(ValueError):
                validate(dict(summary, **{k: value}), prefix, rows)
        rows[0]["sequence"] -= 1
        with self.assertRaisesRegex(ValueError, "missing"):
            incidents(summary, rows)

    def test_omitted_triggers_are_explicitly_reported(self):
        summary, rows = timeline()
        summary.update(omitted_triggers=12, triggers=14)
        self.assertEqual(len(incidents(summary, rows)), 2)
        summary["rows"] += 500
        with self.assertRaisesRegex(ValueError, "incomplete"):
            incidents(summary, rows)


if __name__ == "__main__":
    unittest.main()
