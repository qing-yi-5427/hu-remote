"""Offline checks for Android comparisons and their failure conditions."""

from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import Mock

if __package__:
    from . import native_compare as comparison
    from . import process_metrics
else:
    import native_compare as comparison
    import process_metrics


class NativeReports(TestCase):
    def test_pss_not_rss(self):
        sample = """
        App Summary
                      Pss(KB)                        Rss(KB)
           Java Heap:    1500                           1700
         Native Heap:    2501                           2700
            Graphics:    3600                           3600
           TOTAL PSS:    9503                         TOTAL RSS: 12500
        """
        self.assertEqual(
            comparison.pss(sample),
            {"totalPssKiB": 9503, "javaPssKiB": 1500, "nativePssKiB": 2501, "graphicsPssKiB": 3600},
        )
        self.assertEqual(comparison.pss("TOTAL RSS: 55000"), {})

    def test_gpu_telemetry_is_optional_and_not_attributed_to_the_app(self):
        self.assertEqual(process_metrics.gpu_metrics("6, 1834\n"), {"hostGpuPct": 6, "hostUsedVRAMMiB": 1834})
        for ambiguous in ("N/A, 100", "120, 0", "9, 12\n1, 13", ""):
            self.assertEqual(process_metrics.gpu_metrics(ambiguous), {})
        self.assertEqual(
            process_metrics.aggregate([{}, {"mainCpuPct": 75}, {"mainCpuPct": 125}]),
            {"mainCpuPct": {"n": 2, "median": 100, "max": 125}},
        )
        self.assertEqual(process_metrics.aggregate([]), {})

    def test_main_cpu_uses_clock_ticks_and_rejects_restarts(self):
        self.assertEqual(comparison.cpu((10, 1, 100), (10, 4, 550), 100), 150)
        self.assertIsNone(comparison.cpu(None, (1, 2, 3), 100))
        for invalid in ((11, 4, 550), (10, 1, 550), (10, 3, 90)):
            with self.assertRaises(ValueError):
                comparison.cpu((10, 1, 100), invalid, 100)

    def test_gl_producer_must_be_unique_and_belong_to_native_app(self):
        dev = Mock()
        app = SimpleNamespace(native=True)
        host = "top.qyvega.hu.nativeqa.debug/top.qyvega.hu.MainActivity"
        blast = f"SurfaceView[{host}](BLAST)#21"
        old = blast.replace("nativeqa.", "")
        dev.shell.return_value = "\n".join((old, blast, host + "#25"))
        self.assertEqual(comparison.producer(dev, app), ("gles", blast))
        for invalid in (old, host + "#25", blast + "\n" + blast + "2"):
            dev.shell.return_value = invalid
            with self.assertRaises(ValueError):
                comparison.producer(dev, app)

    def test_profiles_have_distinct_stages(self):
        values = {"p50": 1, "p95": 2, "p99": 3, "p100": 4}
        valid = {
            "ms": 10000,
            "direct": 600,
            "frames": 600,
            "uploadMs": values,
            "submitMs": values,
            "submitGapMs": values,
            "variant": "N",
            "overflow": False,
        }
        sanitized = comparison.native_stages(dict(valid, unrelated="ignore"), 10)
        self.assertNotIn("unrelated", sanitized)
        self.assertEqual(sanitized["submitGapMs"]["max"], 4)
        for invalid in (
            {"overflow": True},
            {"direct": 599},
            {"variant": "B"},
            {"ms": 11000},
            {"ms": float("nan")},
            {"submitMs": dict(values, p50=3)},
            {"uploadMs": dict(values, p95=False)},
        ):
            with self.assertRaises(ValueError):
                comparison.native_stages(dict(valid, **invalid), 10)
