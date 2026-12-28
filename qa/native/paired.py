"""Audit an A/B/B/A set on the same encrypted Windows loopback peer.

The output preserves every run and reports per-run percentiles. Only resource
means are combined. Passing structural checks is not a performance verdict.
"""

import argparse
import json
import math
import statistics
from pathlib import Path

from submissions import report

ORDER = ("reference", "native", "native", "reference")
RESOURCE = (
    "cpu_cores",
    "gpu_3D_pct",
    "gpu_VideoDecode_pct",
    "working_set_mib",
    "private_mib",
    "vram_mib",
    "shared_mib",
    "host_cpu_pct",
    "background_gpu_3D_pct",
    "web_runtime",
    "nvdec",
)
SOURCE = (
    "mode",
    "media_sha256",
    "size",
    "stripes",
    "sent",
    "video_hz",
    "sender_reports",
    "hevc_vui",
    "initial_codec",
    "requested_codec",
    "interactive",
    "driver_enabled",
)
SCHEDULE = ("seconds", "pause_ms", "media_only_route", "theme", "language", "clicks")


def metrics(row):
    steady = row["steady_resources"] or {}
    return {k: steady.get(k) or {} for k in RESOURCE}


def check(runs):
    if len(runs) != len(ORDER):
        raise ValueError("expected exactly four runs")
    problems = []
    first = runs[0]
    previous = None
    for index, row in enumerate(runs):
        tag = str(index + 1)
        start, last = row["capture_ns"]
        if not 0 < start < last or (previous is not None and start <= previous):
            problems.append("overlapping or out-of-order captures at " + tag)
        previous = last
        if row["build"] != ORDER[index]:
            problems.append("wrong A/B/B/A order at " + tag)
        if row["schedule"].get("diagnostics"):
            problems.append("diagnostics panel can perturb timings at " + tag)
        if row["errors"]:
            problems.append("failed media checks in " + tag)
        if any(row[k] != first[k] for k in SOURCE) or row["schedule"] != first["schedule"]:
            problems.append("mismatched stimulus or launch settings at " + tag)
        if (
            row["unique"] != row["sent"]
            or row["acks"] != row["stripes"] * row["sent"]
            or row["invalid"]
            or row["reversed"]
            or row["missing"]
            or row["all"]["interval_ms"] is None
        ):
            problems.append("incomplete presentation or feedback at " + tag)
        latency = row["all"]["sent_to_submit_ms"]
        if not latency or latency["min"] < 0:
            problems.append("uncertain sender completion time at " + tag)
        probe = row.get("probe")
        if (
            not probe
            or probe.get("qa_environment") != {}
            or probe.get("disable_nvdec_set") is not False
            or row["driver_enabled"] is not True
            or row["interactive"] is not False
        ):
            problems.append("unverified or non-default probe flags at " + tag)
        clicks = row.get("clicks")
        if (clicks or {}).get("matched", 0) != row["schedule"]["clicks"] or (clicks or {}).get(
            "requested", 0
        ) != row["schedule"]["clicks"]:
            problems.append("incomplete click response at " + tag)
        groups = metrics(row)
        for name, samples in groups.items():
            mean = samples.get("mean")
            if (
                samples.get("n", 0) < 2
                or not isinstance(mean, (int, float))
                or not math.isfinite(mean)
            ):
                problems.append(f"missing {name} samples at {tag}")
        if groups["web_runtime"].get("mean") != int(ORDER[index] == "reference"):
            problems.append("unexpected web runtime at " + tag)
        if row["build"] == "native" and row.get("backends") != ["nvdec-d3d11"]:
            problems.append("native video path changed at " + tag)
        if groups["nvdec"].get("mean") != 1:
            problems.append("NVDEC not present throughout " + tag)
    for a, b in ((0, 3), (1, 2)):
        if runs[a]["sha256"] != runs[b]["sha256"] or runs[a].get("probe") != runs[b].get("probe"):
            problems.append("executable or decoder changed within " + ORDER[a])
    if runs[0]["sha256"] == runs[1]["sha256"]:
        problems.append("reference and native binaries must differ")
    return problems


def compare(runs):
    problems = check(runs)
    compact = []
    for row in runs:
        selected = {
            k: v for k, v in row.items() if k not in ("resources", "steady_resources", "capture_ns")
        }
        selected["steady_resources"] = metrics(row)
        compact.append(selected)
    result = {
        "order": list(ORDER),
        "limits": [
            "Synthetic fixed-rate source. A successful DXGI submission is not scanout.",
            "The click bank is fixed. The marker switches when the peer receives the actual click.",
            "Per-run percentiles include startup. Resource means exclude the first second of media.",
            "Observe input pacing differences and background utilization before interpreting changes.",
        ],
        "errors": problems,
        "runs": compact,
    }
    if not problems:
        result["resource_means"] = {
            name: {
                build: statistics.mean(
                    r["steady_resources"][name]["mean"] for r in compact if r["build"] == build
                )
                for build in ORDER[:2]
            }
            for name in RESOURCE
        }
    return result


def gap_alignment(sent, samples, rate):
    """Compare the end of each long send interval with the nearest sampler completion."""
    from bisect import bisect_left
    from itertools import pairwise

    if any(b <= a for a, b in pairwise(samples)):
        raise ValueError("out-of-order sample clock")
    gaps = [b for a, b in pairwise(sent) if (b - a) * rate > 2_000_000_000]
    if not samples:
        return None
    offsets = []
    for end in gaps:
        i = bisect_left(samples, end)
        offsets.append(min(abs(t - end) for t in samples[max(0, i - 1) : i + 1]))
    return {
        "gaps": len(gaps),
        "within_2ms": sum(d <= 2_000_000 for d in offsets),
        "within_5ms": sum(d <= 5_000_000 for d in offsets),
    }


def read_run(path):
    raw = json.loads((path / "result.json").read_text(encoding="utf8"))
    peer = json.loads((path / "peer.json").read_text(encoding="utf8"))
    row = report(path)
    row["capture_ns"] = (raw["started_ns"], peer["sent_ns"][-1])
    row["schedule"] = {key: raw[key] for key in SCHEDULE if key != "pause_ms"}
    row["schedule"]["pause_ms"] = peer["sessions"][0]["pauseMs"]
    row["schedule"]["separate_sampler"] = raw.get("separate_sampler", False)
    if raw.get("diagnostics"):
        row["schedule"]["diagnostics"] = True
    row["schedule"]["send_brackets"] = "send_duration_ms" in row
    samples = json.loads((path / "resources.json").read_text(encoding="utf8"))
    row["gap_alignment"] = gap_alignment(
        peer["sent_ns"], [s["sampled_ns"] for s in samples], row["video_hz"]
    )
    return row


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("path", type=Path, nargs=4, help="reference, native, native, reference")
    ap.add_argument("--output", type=Path, required=True)
    args = ap.parse_args()
    if len({p.resolve() for p in args.path}) != 4:
        ap.error("supply four independent captures")
    result = compare([read_run(p) for p in args.path])
    with args.output.open("x", encoding="utf8", newline="\n") as file:
        json.dump(result, file, indent=2, ensure_ascii=False, allow_nan=False)
        file.write("\n")
    print(json.dumps({k: v for k, v in result.items() if k in ("errors", "resource_means")}))
    return int(bool(result["errors"]))


if __name__ == "__main__":
    raise SystemExit(main())
