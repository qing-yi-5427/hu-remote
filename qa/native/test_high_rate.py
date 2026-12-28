"""Check scheduling and deliberate cross-group mismatches without launching an app."""

import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from high_rate import CASES, ORDER, SECONDS, audit, capture, sequence
from test_paired import sample


def matrix():
    rows = {}
    for case, ids in sequence(96):
        for j, i in enumerate(ids):
            row = sample(j)
            sent = SECONDS * case.hz
            row.update(
                mode=case.mode,
                initial_codec=case.mode,
                requested_codec=case.mode,
                sender_reports=case.clicks == 0,
                stripes=4,
                video_hz=case.hz,
                size=[3840, 2160],
                sent=sent,
                unique=sent,
                acks=4 * sent,
                capture_ns=(100 * i, 100 * i + 80),
                send_duration_ms={"n": sent},
                hevc_vui={"color_primaries": "smpte432", "pix_fmt": "yuv444p"}
                if case.mode == "hevc"
                else None,
                schedule={
                    "language": "zh-CN",
                    "theme": "system",
                    "seconds": SECONDS,
                    "clicks": case.clicks,
                    "media_only_route": False,
                    "pause_ms": 0,
                    "separate_sampler": True,
                    "send_brackets": True,
                },
            )
            if case.clicks:
                row["clicks"] = {"matched": case.clicks, "requested": case.clicks}
            row["all"].update(submitted_before_send=0, submitted_during_send=0)
            rows[Path(f"ab-{i}")] = row
    return rows


class Rates(unittest.TestCase):
    def test_order_flags_and_one_resource_result_per_valid_group(self):
        data = matrix()
        self.assertEqual(len(data), 32)
        report = audit(Path("."), 96, data.__getitem__)
        self.assertEqual(len(report), 8)
        for case in CASES:
            group = report[case.name]
            self.assertFalse(group["errors"])
            self.assertIn("resource_means", group)
            self.assertEqual(tuple(r["build"] for r in group["runs"]), ORDER)
            self.assertIn("--separate-sampler", case.flags())
            self.assertEqual("--sender-reports" in case.flags(), not case.clicks)
            self.assertEqual("--clicks" in case.flags(), bool(case.clicks))
            self.assertEqual("p3" in case.flags(), case.mode == "hevc")

    def test_invalid_runs_are_kept_but_do_not_enter_means(self):
        for issue in ("sampler", "bracket", "uncertain", "hevc", "config", "binary", "overlap"):
            data = matrix()
            for i in range(100, 104):
                row = data[Path(f"ab-{i}")]
                if issue == "sampler":
                    row["schedule"]["separate_sampler"] = False
                if issue == "bracket":
                    row.pop("send_duration_ms")
                if issue == "uncertain":
                    row["all"]["submitted_during_send"] = 1
                if issue == "hevc":
                    row["hevc_vui"]["color_primaries"] = "bt709"
                if issue == "config":
                    row["schedule"]["seconds"] = 30
                if issue == "binary":
                    row["sha256"] += "next"
                if issue == "overlap":
                    row["capture_ns"] = (i * 100 - 100, i * 100 - 20)
            with self.subTest(issue=issue):
                result = audit(Path("."), 96, data.__getitem__)
                invalid = result["hevc120"]
                self.assertTrue(invalid["errors"])
                self.assertNotIn("resource_means", invalid)
                self.assertEqual(len(invalid["runs"]), 4)
                self.assertFalse(result["avc144"]["errors"])

    def test_existing_last_path_prevents_every_launch(self):
        with tempfile.TemporaryDirectory() as tmp, patch("high_rate.subprocess.run") as run:
            root = Path(tmp)
            (root / "ab-127").mkdir()
            with self.assertRaises(FileExistsError):
                capture(root, 96, {})
            run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
