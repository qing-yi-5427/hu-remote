"""Offline reporting. Never create a client or reuse a capture folder."""

import contextlib
import io
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from high_rate import audit, main
from high_rate_markdown import render
from test_high_rate import matrix


def fixture():
    rows = matrix()
    for n, row in enumerate(rows.values()):
        row.update(
            repeated=1,
            missing_pct=0,
            launch_to_submit_ms=400 + n,
            actual_send_hz=row["video_hz"] - 0.1,
            source_gaps_over_two_periods=0,
        )
        row["all"].update(
            submit_gaps_over_two_periods=n,
            interval_ms={"p50": 6.0, "p95": 7.0, "p99": n + 9.0},
            sent_to_submit_ms={"min": 0.1, "p50": 2.0, "p95": 3.0, "p99": 4.0},
        )
        if "clicks" in row:
            row["clicks"]["intervals_ms"] = {
                "posted_to_submit": {"p50": 4.0, "p95": 5.0, "p99": 7.0}
            }
    return rows


class HighRateReport(unittest.TestCase):
    def test_separate_runs_clicks_and_resource_means(self):
        groups = audit(Path("."), 96, fixture().__getitem__)
        text = render(groups)
        self.assertIn("| 96 A | 1728/1728 | 0.000 | 400.0 | 6.00 / 7.00 / 9.00 |", text)
        self.assertIn("| 97 B | 1728/1728 | 0.000 | 401.0 | 6.00 / 7.00 / 10.00 |", text)
        self.assertEqual(text.count("| 64/64 |"), 8)
        self.assertIn("| 105 B | 64/64 | — | — | 4.00 / 5.00 / 7.00 |", text)
        self.assertIn("| hevc120 A | 1.625 |", text)
        self.assertIn("| avc120 B | 1.625 |", text)
        self.assertEqual(text, render(groups))

    def test_failed_groups_retain_negative_times_and_never_show_resource_comparisons(self):
        rows = fixture()
        broken = rows[Path("ab-96")]
        broken["all"]["sent_to_submit_ms"].update(min=-5.5, p50=-1.125)
        broken["all"]["submitted_during_send"] = 2
        group = audit(Path("."), 96, rows.__getitem__)
        self.assertTrue(group["avc144"]["errors"])
        text = render(group)
        self.assertIn("uncertain sender completion", text)
        self.assertIn("-1.12 / 3.00 / 4.00", text)
        self.assertNotIn("| avc144 A |", text)
        self.assertIn("| 96 A | 143.90 | 6912 | 1 | 0 | 0 | 0 | 2 |", text)
        self.assertIn("| hevc120 A |", text)

    def test_restarts_and_incomplete_edges_do_not_create_latency_estimates(self):
        rows = fixture()
        rows[Path("ab-109")]["clicks"]["pressed"] = 63
        rows[Path("ab-109")]["errors"] = ["missing edge"]
        failed = rows[Path("ab-113")]
        failed.update(unmatched_offers=4, sent=1395, errors=["restarted"])
        for k in ("all", "unique", "missing_pct", "actual_send_hz"):
            del failed[k]
        groups = audit(Path("."), 96, rows.__getitem__)
        self.assertNotIn("resource_means", groups["avc90"])
        text = render(groups)
        self.assertIn("| 109 B | 64/64 | — | — | — |", text)
        self.assertIn("| 113 B | —/1395 | — | — | 协商 4 次 | — |", text)
        self.assertIn("| 114 B | 1080/1080 |", text)
        self.assertNotIn("| avc90 B |", text)

    def test_do_not_capture_when_a_report_destination_is_invalid(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            output = root / "report.json"
            existing = root / "prior.md"
            existing.write_text("keep", encoding="utf8")
            for bad in (output, existing, root / "absent" / "bad.md"):
                args = [
                    "high_rate.py",
                    "--root",
                    tmp,
                    "--output",
                    str(output),
                    "--capture",
                    "--markdown",
                    str(bad),
                ]
                with (
                    patch("sys.argv", args),
                    patch("high_rate.capture") as capture,
                    contextlib.redirect_stderr(io.StringIO()) as stderr,
                    self.assertRaises(SystemExit),
                ):
                    main()
                self.assertIn("distinct Markdown", stderr.getvalue())
                capture.assert_not_called()
            self.assertFalse(output.exists())
            self.assertEqual(existing.read_text(encoding="utf8"), "keep")

    def test_the_json_and_markdown_are_generated_from_the_same_audit(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "report.json"
            report = Path(tmp) / "report.md"
            groups = audit(Path("."), 96, fixture().__getitem__)
            args = [
                "high_rate.py",
                "--root",
                tmp,
                "--output",
                str(output),
                "--markdown",
                str(report),
            ]
            with (
                patch("sys.argv", args),
                patch("high_rate.audit", return_value=groups) as read,
                contextlib.redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(main(), 0)
            read.assert_called_once()
            self.assertTrue(output.exists())
            self.assertEqual(report.read_text(encoding="utf8"), render(groups))
