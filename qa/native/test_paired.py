import unittest

from paired import ORDER, RESOURCE, SOURCE, compare, gap_alignment


def sample(index):
    native = ORDER[index] == "native"
    res = {k: {"n": 10, "mean": index + 0.125} for k in RESOURCE}
    res["web_runtime"]["mean"] = int(not native)
    res["nvdec"]["mean"] = 1
    return {
        **dict.fromkeys(SOURCE, "fixture"),
        "build": ORDER[index],
        "capture_ns": (index * 100 + 10, index * 100 + 50),
        "sha256": ORDER[index],
        "mode": "h264",
        "sent": 300,
        "unique": 300,
        "stripes": 4,
        "acks": 1200,
        "invalid": 0,
        "missing": 0,
        "reversed": 0,
        "schedule": {"clicks": 0},
        "errors": [],
        "driver_enabled": True,
        "interactive": False,
        "all": {"interval_ms": {"p99": 21.2 + index}, "sent_to_submit_ms": {"min": 0.3}},
        "backends": ["nvdec-d3d11"] if native else None,
        "probe": {"disable_nvdec_set": False, "qa_environment": {}},
        "resources": {"not-a-steady-sample": 1},
        "steady_resources": res,
    }


class Pairs(unittest.TestCase):
    def test_active_diagnostic_panel_is_not_a_performance_sample(self):
        rows = [sample(i) for i in range(4)]
        for row in rows:
            row["schedule"]["diagnostics"] = True
        self.assertTrue(compare(rows)["errors"])

    def test_keeps_tails_separate_from_resource_means(self):
        rows = [sample(i) for i in range(4)]
        rows[3]["steady_resources"]["cpu_cores"]["mean"] += 1
        result = compare(rows)
        self.assertFalse(result["errors"])
        self.assertEqual(
            result["resource_means"]["cpu_cores"], {"native": 1.625, "reference": 2.125}
        )
        for i, r in enumerate(result["runs"]):
            self.assertEqual(r["all"]["interval_ms"]["p99"], 21.2 + i)
            self.assertNotIn("resources", r)

    def test_suppress_means_on_invalid_or_unverified_trials(self):
        for field, bad in [
            ("errors", ["lost"]),
            ("sha256", "other"),
            ("build", "native"),
            ("media_sha256", "other"),
            ("sender_reports", True),
            ("acks", 1199),
            ("unique", 299),
            ("reversed", 1),
            ("probe", None),
            ("capture_ns", (101, 201)),
            ("driver_enabled", False),
            ("schedule", {"clicks": 1}),
            ("steady_resources", None),
            ("all", {"interval_ms": {"p99": 8}, "sent_to_submit_ms": {"min": -0.01}}),
        ]:
            rows = [sample(i) for i in range(4)]
            rows[0][field] = bad
            with self.subTest(field=field):
                result = compare(rows)
                self.assertTrue(result["errors"])
                self.assertNotIn("resource_means", result)
                self.assertEqual(len(result["runs"]), 4)

    def test_gap_alignment_uses_the_closest_sample_and_requires_monotonic_order(self):
        sent = [i * 1_000_000 for i in (0, 20, 60, 100, 130, 200)]
        self.assertIsNone(gap_alignment(sent, [], 60))
        sample = [i * 1_000_000 for i in (58, 105, 180)]
        self.assertEqual(
            gap_alignment(sent, sample, 60), {"gaps": 3, "within_2ms": 1, "within_5ms": 2}
        )
        with self.assertRaises(ValueError):
            gap_alignment(sent, sample[::-1], 60)

    def test_missing_module_samples_are_not_zero(self):
        rows = [sample(i) for i in range(4)]
        rows[2]["steady_resources"]["web_runtime"] = {"n": 1, "mean": 0}
        self.assertTrue(compare(rows)["errors"])
        with self.assertRaises(ValueError):
            compare(rows[:3])


if __name__ == "__main__":
    unittest.main()
