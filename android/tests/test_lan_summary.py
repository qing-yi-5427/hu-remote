import json
from unittest import TestCase

if __package__:
    from . import lan_observe, lan_summary, probe
else:
    import lan_observe
    import lan_summary
    import probe


def sample():
    return {
        "apk": {lan_observe.TARGET: "a" * 64, lan_observe.OBSERVER: "b" * 64},
        "mode": "hevc",
        "size": "3840x2160",
        "synthetic": False,
        "mismatchPin": False,
        "seconds": 45,
        "temporaryRemoved": True,
        "mappingsRemoved": True,
        "passed": False,
        "android": {"stage": "sample", "commits": 73, "failureCode": 1, "interruptedAfterMs": 5234},
        "surface": {"valid": False, "fps": 60, "layer": "private"},
        "resources": {"partial": True, "measures": {"hostCpuPct": {"max": 92.1}}},
        "forward": {"video": 1234},
    }


def export(report):
    return lan_summary.row(json.dumps(report).encode(), 16)


class LanSummary(TestCase):
    def test_interrupted_sample_preserved_without_manufacturing_metrics(self):
        report = sample()
        report["address"] = "private"
        report["android"].update(error="private", sampleStartNs=1337)
        row = export(report)
        self.assertEqual(row["run"], 16)
        self.assertEqual(row["passed"], 0)
        self.assertEqual(row["android_failureCode"], 1)
        self.assertEqual(row["android_interruptedAfterMs"], 5234)
        self.assertIsNone(row["android_sampleMs"])
        self.assertIsNone(row["surface_fps"])
        self.assertIsNone(row["surface_layer"])
        self.assertNotIn("private", repr(row))
        self.assertNotIn("android_sampleStartNs", row)
        self.assertEqual(row["resources_partial"], 1)
        self.assertEqual(row["hostCpuPct_max"], 92.1)

    def test_output_has_only_expected_categories_and_numbers(self):
        for key, value in (
            ("stage", "private"),
            ("commits", "=123"),
            ("commits", float("nan")),
            ("sampleVisible", 1),
            ("failureCode", False),
        ):
            report = sample()
            report["android"][key] = value
            with self.assertRaises(probe.ProbeError):
                export(report)
        with self.assertRaises(probe.ProbeError):
            export(dict(sample(), mode="private"))
        valid = dict(sample(), surface={"valid": True, "layer": "main-window", "fps": 18.3})
        self.assertEqual(export(valid)["surface_fps"], 18.3)
        valid["surface"]["layer"] = "private"
        with self.assertRaises(probe.ProbeError):
            export(valid)
