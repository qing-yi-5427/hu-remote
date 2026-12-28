"""Reproduce the isolated 4K A/B/B/A matrix or audit existing captures offline.

The private Windows runner is invoked only with --capture. Each capture gets a
new directory. Per-run timing distributions are never averaged together.
"""

import argparse
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import NamedTuple

from high_rate_markdown import render
from paired import ORDER, SCHEDULE, compare, read_run

SECONDS = 12
HERE = Path(__file__).resolve().parent


class Case(NamedTuple):
    name: str
    mode: str
    hz: int
    clicks: int = 0

    def flags(self):
        flags = ["--mode", self.mode, "--hz", str(self.hz), "--separate-sampler"]
        if self.mode == "hevc":
            flags += ["--hevc-vui", "p3"]
        flags += ["--clicks", str(self.clicks)] if self.clicks else ["--sender-reports"]
        return flags


CASES = (
    Case("avc144", "h264", 144),
    Case("hevc120", "hevc", 120),
    Case("click60", "h264", 60, 64),
    Case("click120", "h264", 120, 64),
    Case("avc90", "h264", 90),
    Case("avc60", "h264", 60),
    Case("hevc60", "hevc", 60),
    Case("avc120", "h264", 120),
)


def sequence(first):
    for index, case in enumerate(CASES):
        start = first + len(ORDER) * index
        yield case, list(range(start, start + len(ORDER)))


def check_case(case, row):
    cfg = row["schedule"]
    total = case.hz * SECONDS
    if (
        row["mode"] != case.mode
        or row["initial_codec"] != case.mode
        or row["requested_codec"] != case.mode
        or row["size"] != [3840, 2160]
        or row["stripes"] != 4
        or row["sent"] != total
        or row["video_hz"] != case.hz
        or row["sender_reports"] is not (not case.clicks)
        or cfg["seconds"] != SECONDS
        or cfg["pause_ms"]
        or cfg["media_only_route"]
        or cfg["clicks"] != case.clicks
        or cfg.get("separate_sampler") is not True
    ):
        return "unexpected capture settings"
    vui = row["hevc_vui"] or {}
    if case.mode == "hevc" and (
        vui.get("color_primaries") != "smpte432" or vui.get("pix_fmt") != "yuv444p"
    ):
        return "expected HEVC P3 4:4:4"
    if (
        not cfg.get("send_brackets")
        or (row.get("send_duration_ms") or {}).get("n") != total
        or row["all"].get("submitted_during_send") != 0
        or row["all"].get("submitted_before_send") != 0
    ):
        return "missing or ambiguous final packet timestamps"
    return None


def read_capture(path):
    """Preserve recovery evidence without pairing tokens from different streams."""
    raw = json.loads((path / "result.json").read_text(encoding="utf8"))
    if raw["errors"] and raw["source"] == "loopback":
        peer = json.loads((path / "peer.json").read_text(encoding="utf8"))
        if len(peer["sessions"]) == 1 and (s := peer["sessions"][0])["offers"] > 1:
            return {
                **{k: raw[k] for k in ("build", "mode", "probe", "sha256", "video_hz", "backends")},
                "unmatched_offers": s["offers"],
                "errors": [*raw["errors"], "ambiguous token sequence across negotiations"],
                "capture_ns": (raw["started_ns"], peer["sent_ns"][-1]),
                "sent": len(peer["sent_ns"]),
                "acks": s["acks"],
                "schedule": {
                    **{k: raw[k] for k in SCHEDULE if k != "pause_ms"},
                    "pause_ms": s["pauseMs"],
                    "separate_sampler": raw["separate_sampler"],
                },
                "steady_resources": raw["steady_resources"],
            }
    return read_run(path)


def audit(folder, first, read=read_capture):
    result = {}
    pinned = {}
    previous = 0
    for case, ids in sequence(first):
        rows = [read(folder / f"ab-{i}") for i in ids]
        if any("unmatched_offers" in row for row in rows):
            group = {
                "order": list(ORDER),
                "errors": [
                    f"{i} failed media checks"
                    for i, row in zip(ids, rows, strict=True)
                    if row["errors"]
                ],
                "runs": [
                    {k: v for k, v in row.items() if k not in ("capture_ns", "resources")}
                    for row in rows
                ],
            }
        else:
            group = compare(rows)
        group["ids"] = ids
        for i, row in zip(ids, rows, strict=True):
            if "unmatched_offers" in row:
                issue = f"{row['unmatched_offers']} offers, no unique timing mapping"
            else:
                issue = check_case(case, row)
            if issue:
                group["errors"].append(f"{i} {issue}")
            start, last = row["capture_ns"]
            if start <= previous:
                group["errors"].append(f"{i} reused or overlapping capture")
            previous = last
            key = row["build"]
            config = (
                row["sha256"],
                row["probe"],
                row["schedule"]["language"],
                row["schedule"]["theme"],
            )
            if config != pinned.setdefault(key, config):
                group["errors"].append(f"{i} changed application, decoder or appearance")
        if group["errors"]:
            group.pop("resource_means", None)
        result[case.name] = group
    return result


def verify_previous(path, case, build, digest):
    """Keep a failed measurement, but never step past a failed runner."""
    raw = json.loads((path / "result.json").read_text(encoding="utf8"))
    if (
        raw["build"] != build
        or raw["sha256"] != digest
        or raw["mode"] != case.mode
        or raw["video_hz"] != case.hz
        or raw["seconds"] != SECONDS
        or raw["clicks"] != case.clicks
        or raw["sender_reports"] is not (not case.clicks)
        or raw["separate_sampler"] is not True
        or raw["source"] != "loopback"
        or raw["theme"] != "system"
        or raw["language"] != "zh-CN"
        or raw["requested_size"] != "3840x2160"
        or raw["requested"] is not True
        or any(raw[k] for k in ("code", "timed_out", "forced", "worker_failed", "children_left"))
    ):
        raise ValueError(f"unexpected run or unclean exit in {path}")
    row = read_capture(path)
    if raw["errors"] and not row["errors"]:
        raise ValueError(f"unreported runner errors in {path}")
    return raw["errors"]


def capture(folder, first, builds, resume=False):
    jobs = [
        (case, i, build, folder / f"ab-{i}")
        for case, ids in sequence(first)
        for i, build in zip(ids, ORDER, strict=True)
    ]
    if resume:
        digests = {k: hashlib.sha256(path.read_bytes()).hexdigest() for k, path in builds.items()}
        while jobs and jobs[0][-1].exists():
            case, i, build, path = jobs.pop(0)
            errors = verify_previous(path, case, build, digests[build])
            print(i, "retained", errors, flush=True)
    if any(path.exists() for *_, path in jobs):
        raise FileExistsError("capture paths must be new")
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith("HU_QA_") and k != "HU_REMOTE_DISABLE_NVDEC"
    }
    for case, i, build, path in jobs:
        print(i, case.name, build, flush=True)
        proc = subprocess.run(
            [
                sys.executable,
                "-X",
                "utf8",
                "-B",
                str(HERE / "windows_ab.py"),
                "--build",
                build,
                "--exe",
                str(builds[build]),
                "--seconds",
                str(SECONDS),
                "--output",
                str(path),
                *case.flags(),
            ],
            check=False,
            env=env,
            stdout=subprocess.DEVNULL,
        )
        if proc.returncode == 1 and (path / "result.json").is_file():
            digest = hashlib.sha256(builds[build].read_bytes()).hexdigest()
            errors = verify_previous(path, case, build, digest)
            if errors:
                print(i, "rejected", errors, flush=True)
                continue
        proc.check_returncode()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True, help="parent of ab-N capture folders")
    parser.add_argument("--first", type=int, default=1)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--markdown", type=Path, help="also write a new per-run timing and resource report"
    )
    parser.add_argument("--capture", action="store_true")
    parser.add_argument(
        "--resume", action="store_true", help="retain a contiguous prefix from the same executables"
    )
    parser.add_argument("--reference", type=Path)
    parser.add_argument("--native", type=Path)
    args = parser.parse_args()
    if args.first < 1 or args.output.exists() or not args.output.parent.is_dir():
        parser.error("use a positive first ID and a new report in an existing folder")
    if args.markdown is not None and (
        args.markdown.exists()
        or not args.markdown.parent.is_dir()
        or args.markdown.resolve() == args.output.resolve()
    ):
        parser.error("use a new distinct Markdown report in an existing folder")
    if args.capture:
        if not (args.reference and args.native):
            parser.error("capture requires --reference and --native instrumented executables")
        builds = {k: getattr(args, k).resolve(strict=True) for k in ORDER[:2]}
        if len(set(builds.values())) != 2 or any(
            b"HU_QA_PRESENT_LOG" not in exe.read_bytes() for exe in builds.values()
        ):
            parser.error("use distinct executables with the submission hook")
        capture(args.root, args.first, builds, args.resume)
    elif args.native or args.reference or args.resume:
        parser.error("executable paths and --resume only apply with --capture")
    result = audit(args.root, args.first)
    with args.output.open("x", encoding="utf8", newline="\n") as stream:
        json.dump(result, stream, allow_nan=False, ensure_ascii=False, indent=2)
        stream.write("\n")
    if args.markdown is not None:
        content = render(result)
        with args.markdown.open("x", encoding="utf8", newline="\n") as stream:
            stream.write(content)
    for name, group in result.items():
        print(name, group["ids"], group["errors"])
    return int(any(group["errors"] for group in result.values()))


if __name__ == "__main__":
    raise SystemExit(main())
