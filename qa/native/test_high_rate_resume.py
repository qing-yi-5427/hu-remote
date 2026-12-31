"""No external process or desktop is used to exercise capture recovery."""

import contextlib
import hashlib
import io
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from high_rate import CASES, ORDER, capture, read_capture, verify_previous


class Resume(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.builds = {build: self.root / build for build in ORDER[:2]}
        for build, path in self.builds.items():
            path.write_bytes(build.encode())
        self.first = self.root / "ab-96"
        self.digest = hashlib.sha256(b"reference").hexdigest()
        self.raw = {
            "started_ns": 1,
            "build": "reference",
            "sha256": self.digest,
            "probe": {},
            "backends": [],
            "mode": "h264",
            "source": "loopback",
            "seconds": 12,
            "video_hz": 144,
            "sender_reports": True,
            "separate_sampler": True,
            "clicks": 0,
            "media_only_route": False,
            "requested": True,
            "language": "zh-CN",
            "theme": "system",
            "requested_size": "3840x2160",
            "code": 0,
            "forced": False,
            "worker_failed": False,
            "timed_out": False,
            "children_left": 0,
            "steady_resources": {},
            "errors": ["multiple offers"],
        }
        self.peer = {
            "sessions": [{"offers": 4, "pauseMs": 0, "acks": 7}],
            "sent_ns": [10, 20],
        }

    def write_prefix(self, **changes):
        self.first.mkdir(exist_ok=True)
        (self.first / "result.json").write_text(json.dumps(self.raw | changes), encoding="utf8")
        (self.first / "peer.json").write_text(json.dumps(self.peer), encoding="utf8")

    def test_resume_is_explicit_and_preserves_rejected_prefix(self):
        self.write_prefix()
        raw = (self.first / "result.json").read_bytes()
        with patch("high_rate.subprocess.run") as run, contextlib.redirect_stdout(io.StringIO()):
            with self.assertRaises(FileExistsError):
                capture(self.root, 96, self.builds)
            run.assert_not_called()
            run.return_value = subprocess.CompletedProcess([], 0)
            capture(self.root, 96, self.builds, resume=True)
            self.assertEqual(run.call_count, 31)
            for i, call in enumerate(run.call_args_list, 97):
                args = call.args[0]
                self.assertEqual(args[args.index("--output") + 1], str(self.root / f"ab-{i}"))
                self.assertEqual(args[args.index("--build") + 1], ORDER[(i - 96) % 4])
        self.assertEqual((self.first / "result.json").read_bytes(), raw)
        row = read_capture(self.first)
        self.assertEqual((row["unmatched_offers"], row["sent"], row["acks"]), (4, 2, 7))
        self.assertNotIn("all", row)
        self.assertTrue(row["errors"])

    def test_reject_holes_different_builds_and_unclean_shutdown(self):
        with patch("high_rate.subprocess.run") as run, contextlib.redirect_stdout(io.StringIO()):
            for key, value in (
                ("sha256", "other"),
                ("video_hz", 90),
                ("children_left", 1),
                ("requested", False),
                ("forced", True),
                ("code", 1),
                ("timed_out", True),
                ("worker_failed", True),
                ("language", "en"),
                ("source", "LAN"),
            ):
                with self.subTest(key=key):
                    self.write_prefix(**{key: value})
                    with self.assertRaises(ValueError):
                        capture(self.root, 96, self.builds, resume=True)
            self.write_prefix()
            (self.root / "ab-98").mkdir()
            with self.assertRaises(FileExistsError):
                capture(self.root, 96, self.builds, resume=True)
            run.assert_not_called()

    def test_a_completed_rejection_is_retained_but_an_unexplained_exit_stops(self):
        def run(args, **kwargs):
            path = Path(args[args.index("--output") + 1])
            if path == self.first:
                self.write_prefix()
            return subprocess.CompletedProcess(args, 1)

        with (
            patch("high_rate.subprocess.run", side_effect=run) as runner,
            contextlib.redirect_stdout(io.StringIO()),
            self.assertRaises(subprocess.CalledProcessError),
        ):
            capture(self.root, 96, self.builds)
        self.assertEqual(runner.call_count, 2)
        self.write_prefix(errors=[])
        with (
            patch("high_rate.read_run", side_effect=ValueError("ambiguous token sequence")),
            self.assertRaises(ValueError),
        ):
            verify_previous(self.first, CASES[0], "reference", self.digest)


if __name__ == "__main__":
    unittest.main()
