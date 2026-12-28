import unittest

from rate_audit import FIELDS, SCALE, inspect
from water import WIDTH_US, new_bin


def session(count=44):
    fields = sorted(FIELDS)
    bins = []
    samples = []
    for n in range(1, count + 1):
        active = int(n > 42)
        prefetch = 32 * active
        ticks = max(0, 200 * (n - 42))
        expected = ticks * 250
        extra = (expected + SCALE - 1) // SCALE
        nominal = 200 * 480 * n
        raw = nominal + prefetch + extra
        previous_raw = 0 if not samples else samples[-1][fields.index("pulls")]
        point = dict.fromkeys(fields, 0)
        point.update(
            allocated=2238, logical=1056 - prefetch, post_padding=1056 - prefetch,
            requested_millihz=250 * active, applied_millihz=250 * active,
            changes=active, learned=min(30, n), prefetch=prefetch, extra=extra,
            expected=expected, active_ticks=ticks, active_minimum=2130 if active else None,
            pulls=raw, decoded=200 * n + 6, queued=2880 - extra,
            played=nominal + extra, rendered=nominal + extra,
        )
        samples.append([point[k] for k in fields])
        b = new_bin((n - 1) * WIDTH_US)
        b.update(
            pulls=200, min_pairs=2100, max_pairs=4000, sum_pairs=670000,
            arrivals=200, consumed_pairs=raw - previous_raw, partial=n == count,
        )
        bins.append(b)
    return {
        "complete": True, "clocks": {"continuous": True}, "triggers": 0,
        "played": point["played"], "rendered": point["rendered"],
        "authorized_audio": point["decoded"], "waits": 2, "rescued": 2,
        "water": {
            "width_us": WIDTH_US, "capacity_pairs": 1056,
            "overflow_rows": 0, "overflow_bins": 0, "partial_tail": True,
            "last_at_us": count * WIDTH_US - 1, "bins": bins,
            "drift": {"fields": fields, "units_per_pair": SCALE, "samples": samples},
        },
    }


class RateAudit(unittest.TestCase):
    def test_input_and_device_ledgers_are_reconciled(self):
        record = session()
        result = inspect(record)
        self.assertEqual(result["status"], "active")
        self.assertEqual(result["first_active_interval_s"], [84, 86])
        self.assertEqual(result["prefetch_pairs"], 32)
        self.assertEqual(result["extra"], 1)
        self.assertEqual(result["residual"], 0)

    def test_short_or_unmodified_run_cannot_certify_rate_control(self):
        with self.assertRaisesRegex(ValueError, "no rate"):
            inspect(session(40))
        status = inspect(session(40), require_active=False)
        self.assertEqual(status["status"], "idle")

    def test_disarm_input_release_and_cadence_errors_cannot_pass(self):
        for field, value in [
            ("pulls", 96000), ("decoded", 422), ("queued", 1600), ("extra", 9),
            ("rendered", 96000), ("expected", 300000), ("applied_millihz", 255),
            ("disarmed", 4), ("dropped", 10), ("undelivered", 480),
            ("active_minimum", 1583), ("max_residual", SCALE + 1),
            ("post_padding", 0), ("learned", 33), ("prefetch", 0),
        ]:
            with self.subTest(field=field):
                record = session()
                trial = record["water"]["drift"]
                trial["samples"][-1][trial["fields"].index(field)] = value
                with self.assertRaises(ValueError):
                    inspect(record)

    def test_unknown_or_missing_evidence_is_not_coverage(self):
        for field, value in [("complete", False), ("played", 10), ("rescued", 1)]:
            with self.assertRaises(ValueError):
                inspect({**session(), field: value})
        report = session()
        report["water"]["drift"]["samples"][0] = None
        with self.assertRaisesRegex(ValueError, "missing"):
            inspect(report)
        report = session()
        report["water"]["drift"]["fields"].append("unknown")
        with self.assertRaisesRegex(ValueError, "unrecognized"):
            inspect(report)


if __name__ == "__main__":
    unittest.main()
