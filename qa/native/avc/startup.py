"""Summarize the existing QA GPU timer, keeping failed cold starts.

Only timing labels and relative intervals are returned. A missing parser or
first submission is never replaced with zero or with an active-render timing.
"""

import argparse
import json
import math
from itertools import pairwise
from pathlib import Path

BROAD = [
    ("socket-worker", "cuda-context"),
    ("cuda-context", "display-color"),
    ("display-color", "dcomp-target"),
    ("dcomp-target", "d3d-device"),
    ("d3d-device", "swap-chain-shader"),
    ("swap-chain-shader", "atlas-register"),
    ("atlas-register", "interop-warm"),
    ("interop-warm", "parser"),
    ("parser", "first-submit"),
    ("first-submit", "first-stage"),
    ("first-stage", "first-reply"),
]

KNOWN = {phase for pair in BROAD for phase in pair} | {
    "cuda-driver-table", "cuda-init", "cuda-device-count", "cuda-first-device",
    "cuda-first-context", "cuda-first-caps", "cuda-next-adapters", "interop-exports",
    "dxgi-factory", "dxgi-adapter-match", "d3d11-create-device", "swap-factory",
    "swap-chain", "swap-output", "shader-buffer", "shader-vertex", "shader-pixel",
    "first-sequence", "decoder-surfaces", "first-decode", "first-display",
    "socket-ready", "first-commit",
}


def startup(points):
    at = {}
    previous = 0
    for phase, ms in points:
        if (phase not in KNOWN or phase in at or type(ms) not in (float, int)
                or not math.isfinite(ms) or ms < previous):
            raise ValueError("invalid GPU timeline")
        at[phase] = previous = ms
    if not at or next(iter(at)) != "socket-worker":
        raise ValueError("missing timer origin")
    parts = {b: round(at[b] - at[a], 6) for a, b in pairwise(at)}
    broad = {b: round(at[b] - at[a], 6) if a in at and b in at else None for a, b in BROAD}
    first = at.get("first-submit")
    parser = at.get("parser")
    return {
        "parser_ready_ms": parser,
        "first_submit_ms": first,
        "first_stage_ms": at.get("first-stage"),
        "last_recorded": next(reversed(at)),
        "multiple_cuda_attempts": ("cuda-next-adapters" in at
                                   if "cuda-first-device" in at else None),
        "broad_durations_ms": broad,
        "consecutive_durations_ms": parts,
    }


def summarize(lines):
    startup_records = []
    batches = []
    for line in lines:
        data = json.loads(line)
        if isinstance(data, list):
            startup_records.append(startup(data))
        elif isinstance(data, dict) and data.get("kind") == "hevc-active":
            counts = data.get("decodeAheadBatchCountsForSizes1To4")
            if not isinstance(counts, list) or len(counts) != 4 or any(
                    type(count) is not int or count < 0 for count in counts):
                raise ValueError("missing or invalid decoder batch counts")
            batches.append(sum(i * n for i, n in enumerate(counts, 1)))
        else:
            raise ValueError("unrecognized GPU timing record")
    # A presenter may have no CUDA cold trace and a failed open may have
    # no active rendering record. Never zip records from different epochs.
    return {"startup": startup_records, "batch_units": batches}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logs", nargs="+", type=Path, help="one or more QA gpu.jsonl files")
    args = parser.parse_args()
    for path in args.logs:
        with path.open(encoding="utf-8") as stream:
            print(json.dumps(summarize(stream), indent=2))
