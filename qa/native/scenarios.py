"""Shared, fail-closed build selection for isolated Windows scenarios."""

import argparse
import hashlib
import json
from pathlib import Path

import preview
from lan import ROOT
from windows_ab import BASELINE, write


def scenarios(description, cases, exercise):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--build", choices=["release", "native", "package"], required=True)
    parser.add_argument("--exe", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--case", action="append", choices=cases)
    args = parser.parse_args()
    if args.build == "package" and not args.exe:
        parser.error("package checks require --exe")
    if args.case and len(set(args.case)) != len(args.case):
        parser.error("repeat a case in a separate output directory")
    exe = args.exe or ROOT / (
        ".work/stable/hu-remote.exe" if args.build == "release" else "target/release/hu-remote.exe"
    )
    exe = exe.resolve(strict=True)
    sha = hashlib.sha256(exe.read_bytes()).hexdigest()
    if args.build == "release" and sha != BASELINE:
        parser.error("published v0.3.6 hash mismatch")
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    data = {"build": args.build, "sha256": sha, "cases": []}
    if args.build == "package":
        data["package"] = preview.identity(exe)
    for case in args.case or cases:
        result = exercise(exe, args.build, case, out / case)
        print(json.dumps(result), flush=True)
        data["cases"].append(result)
        write(out / "report.json", data)
    return int(any(case["errors"] for case in data["cases"]))
