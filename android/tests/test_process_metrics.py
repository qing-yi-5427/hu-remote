"""Keep every failed Android resource sample identifiable and inadmissible."""

import json
import subprocess
from unittest import TestCase
from unittest.mock import patch

if __package__:
    from . import hp_compare, process_metrics as metrics, test_hp_compare
else:
    import hp_compare
    import process_metrics as metrics
    import test_hp_compare


class ApplicationSampler(TestCase):
    def setUp(self):
        with patch.object(metrics.standard, "Emulator") as emulator:
            self.sampler = metrics.ProcessSampler("unused", "synthetic.application")
            self.shell = emulator.return_value.shell

    def read(self, old=None, *, pid="93284", stat=(34, 8, 1100), hz=100, memory="TOTAL PSS: 19994"):
        self.shell.side_effect = [pid, memory]
        with patch.object(metrics, "task_time", return_value=stat):
            row = {}
            current = self.sampler._application(old, hz, row)
            self.sampler.points.append(row)
            return current

    def test_optional_video_engine_sample_distinguishes_missing_from_zero(self):
        self.assertEqual(metrics.gpu_metrics("2, 3345, 0\n", decoder=True),
                         {"hostGpuPct": 2, "hostUsedVRAMMiB": 3345, "hostDecoderPct": 0})
        self.assertEqual(metrics.gpu_metrics("2, 3345, 14", decoder=True)["hostDecoderPct"], 14)
        for invalid in ("2, 3345", "2, 3345, N/A", "2, 3345, 101", "2, 3345, 1\n2, 3345, 1"):
            self.assertEqual(metrics.gpu_metrics(invalid, decoder=True), {})
        self.assertNotIn("hostDecoderRequested", self.sampler.report())

    def test_optional_guest_clock_exports_bounds_without_absolute_times(self):
        self.assertNotIn("guestClock", self.sampler.report())
        self.sampler.clocks = [(100, 100.02, 714.25), (110, 110.02, 724.25)]
        interval = self.sampler.report()["guestClock"]
        self.assertEqual(interval["reads"], 2)
        self.assertEqual(interval["guestMs"], 10000)
        self.assertEqual((interval["hostMinMs"], interval["hostMaxMs"]), (9980, 10020))
        self.assertLess(interval["ratioMin"], 1)
        self.assertGreater(interval["ratioMax"], 1)
        self.assertNotIn("714.25", json.dumps(interval))
        self.assertEqual(metrics.guest_interval([]), {"reads": 0})
        self.assertEqual(metrics.guest_interval([(1, 2, 3), (1.5, 2.5, 4)]), {"reads": 2})

    def test_optional_guest_clock_rejects_bad_output_and_time_reversal(self):
        clocks = []
        raw = "93284 (app) " + " ".join(["0"] * 20)
        self.shell.return_value = raw
        self.assertIsNotNone(metrics.task_time(self.sampler.dev, self.sampler.package, "93284"))
        self.assertNotIn("/proc/uptime", self.shell.call_args.args)
        self.shell.return_value = "714.25 600.00"
        self.assertTrue(metrics.sample_guest_clock(self.sampler.dev, clocks))
        self.assertIn("/proc/uptime", self.shell.call_args.args)
        for invalid in ("714.24 600.00", "714.25", "missing", "N/A", "inf 60.00"):
            self.shell.return_value = invalid
            self.assertFalse(metrics.sample_guest_clock(self.sampler.dev, clocks))
        self.shell.side_effect = subprocess.CalledProcessError(1, "private-command")
        self.assertFalse(metrics.sample_guest_clock(self.sampler.dev, clocks))
        self.assertEqual(len(clocks), 1)
        self.assertEqual(clocks[0][2], 714.25)

    def test_clean_cpu_sample_uses_ticks_across_one_process_only(self):
        old = self.read()
        self.read(old, stat=(34, 10, 1400))
        report = self.sampler.report()
        self.assertFalse(report["partial"])
        self.assertEqual(report["readFailures"], {})
        self.assertIsNone(report["firstFailedAttempt"])
        self.assertEqual(report["measures"]["mainCpuPct"]["median"], 150)
        self.assertEqual(report["measures"]["totalPssKiB"]["n"], 2)
        self.assertNotIn("93284", json.dumps(report))

    def test_same_pid_restart_or_changed_pid_invalidates_the_run(self):
        previous = self.read()
        self.assertIsNone(self.read(previous, pid="34982", stat=(34, 10, 1400)))
        self.assertIsNone(self.read(previous, stat=(35, 10, 1400)))
        report = self.sampler.report()
        self.assertTrue(report["partial"])
        self.assertEqual(report["readFailures"], {"restart": 2})
        self.assertNotIn("mainCpuPct", report["measures"])

    def test_missing_or_truncated_guest_stats_never_disclose_stderr(self):
        old = self.read()
        for params in (
            {"pid": "93284 23753"},
            {"pid": subprocess.CalledProcessError(1, "private-command")},
            {"stat": None},
            {"stat": (34, 12, 1200), "hz": 0},
            {"memory": "TOTAL RSS: 12"},
            {"memory": subprocess.TimeoutExpired("private-command", 2)},
        ):
            with self.subTest(fields=list(params)):
                self.assertIsNone(self.read(old if "hz" in params else None, **params))
        self.read()
        report = self.sampler.report()
        self.assertEqual(report["attempts"], 8)
        self.assertEqual(report["failedReads"], 6)
        self.assertEqual(report["readFailures"], {"pid": 2, "stat": 1, "ticks": 1, "memory": 2})
        self.assertEqual((report["firstFailedAttempt"], report["lastFailedAttempt"]), (2, 7))
        self.assertNotIn("private-command", json.dumps(report))
        trial = test_hp_compare.trial()
        report["measures"] = trial["resourceRuns"][0]["measures"]
        trial["resourceRuns"] = [report]
        self.assertIn("resources", hp_compare.assess(trial, "3840x2160", 2, 120))
