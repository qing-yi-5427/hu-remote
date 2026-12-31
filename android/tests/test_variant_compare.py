"""Deterministic gates for offline Android presentation comparisons."""

import unittest
from unittest.mock import patch

import variant_compare as compare


def environment(*, hevc=False):
    row = dict.fromkeys(compare.METRICS, 12.0)
    row.update(
        run=1,
        synthetic=1,
        mode="hevc" if hevc else "h264",
        size="1920x1080",
        passed=1,
        mappingsRemoved=1,
        temporaryRemoved=1,
        android_sampleVisible=1,
        android_nativeSrtp=1,
        android_encrypted=1,
        android_streaming=1,
        android_payloadType=100 if hevc else 123,
        android_width=1920,
        android_height=1080,
        android_stripes=4 if hevc else 1,
        android_directLayer=int(not hevc),
        resources_partial=0,
        hostCpuPct_max=35,
        surface_fps=59,
        surface_refreshHz=120,
        surface_valid=1,
        surface_layer="main-window" if hevc else "surfaceview-blast",
        surface_over50ms=0,
    )
    for name in compare.hp_compare.RESOURCES:
        row[name + "_n"] = 3
    for name in (
        "rejected",
        "relayErrors",
        "audioErrors",
        "decoderErrors",
        "mediaThreads",
        "releaseErrors",
        "audioQueueDrops",
        "audioRestarts",
        "assemblyStalls",
        "assemblyMalformed",
        "lost",
    ):
        row["android_" + name] = 0
    source = {
        "width": 1920,
        "height": 1080,
        "stripes": row["android_stripes"],
        "peakFrameSendGapUs": 23999,
        "peakAudioSendGapUs": 23000,
        "offers": 1,
    }
    return row, source


class VariantComparison(unittest.TestCase):
    def test_primary_and_composited_paths_are_verified_separately(self):
        for hevc in (False, True):
            row, source = environment(hevc=hevc)
            self.assertEqual(compare.assess(row, source, 120), [])
            row["android_directLayer"] = int(hevc)
            self.assertIn("path", compare.assess(row, source, 120))

    def test_missing_or_failed_measurements_never_get_an_effect_size(self):
        for key, value in (
            ("android_width", 1280),
            ("surface_fps", 54.99),
            ("surface_over50ms", 1),
            ("android_decoderErrors", 1),
            ("hostCpuPct_max", 40.01),
            ("android_mediaThreads", 1),
            ("surface_p99Ms", None),
            ("android_packetToCommitP99Ms", None),
            ("synthetic", 0),
            ("android_audioQueueDrops", 1),
            ("hostUsedVRAMMiB_n", 1),
        ):
            row, source = environment()
            other = {**row, key: value, "run": 2}
            flags = compare.assess(other, source, 120)
            self.assertTrue(flags, key)
            self.assertEqual(compare.pair({**row, "flags": []}, {**other, "flags": flags})["changes"], {})

    def test_sender_jitter_and_unequal_host_load_are_rejected(self):
        row, source = environment()
        self.assertIn("source-jitter", compare.assess(row, {**source, "peakFrameSendGapUs": 25000}, 120))
        row["flags"] = []
        for key, value in (("hostCpuPct_median", 17.1), ("size", "3840x2160"), ("appSha256", "other")):
            self.assertTrue(compare.pair(row, {**row, key: value, "run": 2})["flags"])

    def test_effect_sign_is_always_candidate_minus_reference(self):
        row, _ = environment()
        row["flags"] = []
        other = {**row, "run": 2, "surface_fps": 60, "android_packetToCommitP99Ms": 5}
        pair = compare.pair(row, other)
        self.assertEqual(pair["changes"]["surface_fps"], 1)
        self.assertEqual(pair["changes"]["android_packetToCommitP99Ms"], -7)

    def test_observer_command_has_no_live_target_path(self):
        args = [
            "variant_compare",
            "--disposable-emulator",
            "emulator-5588",
            "--mode",
            "auto",
            "--b",
            "cadence",
            "--refresh",
            "120",
            "--output",
            "never-used",
            "--host",
            "localhost",
        ]
        with (
            patch("sys.argv", args),
            patch("sys.stderr"),
            patch.object(compare, "run") as execute,
            self.assertRaises(SystemExit),
        ):
            compare.main()
        execute.assert_not_called()
