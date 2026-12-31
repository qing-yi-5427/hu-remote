"""Report native 4K LAN stability from QA clock, process-tree and session counters.

No screenshots, hosts or credentials are included. A sparse Mac stream has no
ground-truth frame count. Never translate elapsed time into a drop estimate.
"""

import argparse
import itertools
import json
import statistics
import struct
from collections import Counter
from pathlib import Path

from lan_present import presentation
from submissions import quantiles

PERIOD_NS = 60_000_000_000
MEMORY = (
    "working_set_mib",
    "private_mib",
    "vram_mib",
    "shared_mib",
    "handles",
    "gdi_objects",
    "user_objects",
)
METRICS = (
    *MEMORY,
    "cpu_cores",
    "gpu_3D_pct",
    "gpu_VideoDecode_pct",
    "gpu_Copy_pct",
    "host_cpu_pct",
    "background_gpu_3D_pct",
    "host_vram_mib",
)
AUDIO = (
    "underflows",
    "device",
    "rejected",
    "dropped",
    "queue_drops",
    "errors",
    "decode_errors",
    "concealed",
    "unavailable",
)
VIDEO = ("late", "superseded", "retired", "catch_ups")
NETWORK = ("malformed", "assembly_malformed", "skipped", "discarded", "audio_late", "audio_lost")


def describe(data):
    values = list(data)
    if not values:
        return None
    return {**quantiles(values), "mean": round(statistics.fmean(values), 5)}


def windows(samples, first_ns, last_ns):
    """Use only counters measured entirely during presentation.

    The time of the previous counter sample is a start bound, not an
    instantaneous measurement. Do not silently replace missing GPU data by zero.
    """
    if last_ns < first_ns:
        raise ValueError("invalid submission span")
    rows = []
    for prev, row in itertools.pairwise(samples):
        if row["sampled_ns"] <= prev["sampled_ns"]:
            raise ValueError("non-monotonic resource samples")
        if first_ns <= prev["sampled_ns"] and row["sampled_ns"] <= last_ns:
            rows.append(row)
    metrics = {k: describe(s[k] for s in rows if k in s) for k in METRICS}
    bins = []
    for start in range(first_ns, last_ns, PERIOD_NS):
        end = min(start + PERIOD_NS, last_ns)
        part = [s for s in rows if start <= s["sampled_ns"] < end]
        medians = {}
        for key in MEMORY:
            values = [s[key] for s in part if key in s]
            if values:
                medians[key] = round(statistics.median(values), 4)
        bins.append(
            {
                "at_s": (start - first_ns) // 1_000_000_000,
                "span_s": round((end - start) / 1e9, 3),
                "n": len(part),
                "medians": medians,
            }
        )
    # Keep the cold-start and partial buckets visible but exclude them from
    # the trend. Never infer an absence of leaks from a short or flat run.
    full = [b for b in bins[1:] if b["span_s"] == 60 and b["n"]]
    change = {}
    if len(full) >= 2:
        for key in MEMORY:
            if key in full[0]["medians"] and key in full[-1]["medians"]:
                change[key] = round(full[-1]["medians"][key] - full[0]["medians"][key], 4)
    return {
        "samples": len(rows),
        "metrics": metrics,
        "minutes": bins,
        "change_full_minutes": change,
        "change_start_s": [b["at_s"] for b in [full[0], full[-1]]] if len(full) >= 2 else None,
    }


def changes(samples, section, keys):
    changes = []
    previous = {}
    for sample in samples:
        current = sample.get(section)
        if current is None:
            continue
        diff = {k: current[k] for k in keys if k in current and previous.get(k, 0) != current[k]}
        if diff:
            changes.append({"t_ms": sample["t"], **diff})
        previous = current
    return changes


def audio_windows(samples, seconds):
    """Three minute bins of active 48 kHz stereo PCM and signed SR skew.

    Filter by local observation time. A missing clock correlation is unknown,
    never a zero or a reason to discard the entire queue measurement.
    """
    buckets = []
    for start in range(0, seconds, 180):
        end = min(start + 180, seconds)
        rows = [
            s["audio"]
            for s in samples
            if start * 1000 <= s["t"] < end * 1000 and s.get("audio", {}).get("decoded")
        ]
        buckets.append(
            {
                "start_s": start,
                "end_s": end,
                "audio_samples": len(rows),
                "queue_ms": describe(r["queue"] / 48 for r in rows if "queue" in r),
                "reserve_ms": describe(r["reserve"] / 48 for r in rows if "reserve" in r),
                "av_clock_ms": describe(
                    r["skew_us"] / 1000 for r in rows if r.get("skew_us") is not None
                ),
            }
        )
    return buckets


def arrival_analysis(frames):
    """Count matched long gaps without merging across decoder generations."""
    totals = {}
    prior = {}
    issues = []
    for frame in frames:
        video = frame.get("video") or {}
        sample = video.get("arrival_timing")
        if sample is None:
            continue
        gen = video["gen"]
        count = sample["observations"]
        n = max(0, count - 1)
        before = sample["first_packet_gaps_over_50_ms"]
        after = sample["notice_gaps_over_50_ms"]
        both = sample["both_over_50_ms"]
        reversed_arrivals = sample["arrival_reversals"]
        counters = count, before, after, both, reversed_arrivals
        if (
            any(type(i) is not int or i < 0 for i in counters)
            or both > min(before, after)
            or before + after - both > n
            or before + reversed_arrivals > n
            or count > video["commits"]
            or any(old > current for old, current in zip(prior.get(gen, ()), counters))
        ):
            if "inconsistent arrival counters" not in issues:
                issues.append("inconsistent arrival counters")
            continue
        prior[gen] = counters
        totals[gen] = {
            "generation": gen,
            "observations": count,
            "commits_at_sample": video["commits"],
            "arrival_reversals": reversed_arrivals,
            "both_over_50_ms": both,
            "arrival_only": before - both,
            "notice_only": after - both,
            "neither": n - (before + after - both),
            "fraction_of_long_notices_with_long_arrival": round(both / after, 6) if after else None,
            "first_packet_to_notice_us": sample["first_packet_to_notice_us"],
        }
    return list(totals.values()), issues


def stripe_clock_analysis(frames, *, expected=False):
    """Validate per-generation QA counters. Equal RTP offsets never grant an SR."""
    latest = {}
    prior = {}
    issues = set()
    combinations = list(itertools.combinations(range(4), 2))
    for frame in frames:
        network = frame.get("network") or {}
        data = network.get("stripe_clocks")
        if data is None:
            if expected and network:
                issues.add("missing stripe clock sample")
            continue
        try:
            gen = data["generation"]
            unique, units = data["unique"], network["media_units"][1:]
            repeats, changed, late = data["repeats"], data["changed_repeats"], data["too_old"]
            pairs = data["pairs"]
            counters = [*units, *unique, repeats, changed, late]
            if (
                type(gen) is not int
                or len(unique) != 4
                or len(units) != 4
                or any(n > total for n, total in zip(unique, units))
                or sum(unique) + repeats + late != sum(units)
                or changed > repeats
                or [tuple(p["stripes"]) for p in pairs] != combinations
            ):
                raise ValueError
            for (a, b), p in zip(combinations, pairs):
                count, equal = p["overlap"], p["equal_rtp"]
                variation, peak = p["different_offset"], p["largest_shift_ticks"]
                one, both = p["one_mapped"], p["both_mapped"]
                counters.extend((count, equal, variation, peak, one, both))
                if (
                    count > min(unique[a], unique[b])
                    or equal > count
                    or variation > max(0, count - 1)
                    or (variation != 0) != (peak != 0)
                    or peak > 2**31
                    or one + both > count
                    or (equal == count and variation)
                ):
                    raise ValueError
            if any(type(x) is not int or x < 0 for x in counters) or any(
                old > new for old, new in zip(prior.get(gen, ()), counters)
            ):
                raise ValueError
            prior[gen] = counters
            latest[gen] = data
        except (TypeError, KeyError, ValueError):
            issues.add("inconsistent stripe clock counters")
    if expected and not latest:
        issues.add("no stripe clock samples")
    return list(latest.values()), sorted(issues)


def stripe_estimates(frames, *, expected=False, clocks_valid=True):
    """Keep estimates isolated from SR-based skew. Reject a contradicted run as a whole."""
    problems = set()
    diagnostics = {}
    samples = []
    direct = 0
    active = 0
    observed = set()
    for row in frames:
        network = row.get("network") or {}
        data = network.get("stripe_clocks") or {}
        sample = data.get("estimate")
        if sample is None:
            if expected and network:
                problems.add("missing stripe estimate totals")
        else:
            try:
                gen = data["generation"]
                units = sample["units"]
                good = sample["consistent_intervals"]
                bad = sample["suspect_intervals"]
                signals = network["sender_reports"][1]
                own = network["correlated_units"][1:]
                total = network["media_units"][1:]
                counts = (*units, good, bad, signals, *own, *total)
                if (
                    type(gen) is not int
                    or len(units) != 4
                    or len(own) != 4
                    or len(total) != 4
                    or units[0] != 0
                    or any(type(v) is not int or v < 0 for v in counts)
                    or any(n + d > t for n, d, t in zip(units, own, total, strict=True))
                    or good > max(0, signals - 1)
                    or (not good and any(units))
                    or any(
                        n and data["pairs"][i]["one_mapped"] < 4 for i, n in enumerate(units[1:])
                    )
                    or any(a > b for a, b in zip(diagnostics.get(gen, ()), counts))
                ):
                    raise ValueError
                if (
                    sample["contradicted"] is not False
                    or data["changed_repeats"]
                    or data["too_old"]
                    or any(p["equal_rtp"] != p["overlap"] for p in data["pairs"])
                ):
                    problems.add("contradictory stripe evidence")
                diagnostics[gen] = counts
            except (IndexError, TypeError, KeyError, ValueError):
                problems.add("inconsistent stripe estimate totals")
        audio = row.get("audio") or {}
        video = row.get("video") or {}
        live = bool(video.get("commits"))
        active += live
        direct += live and audio.get("skew_us") is not None
        estimate = audio.get("estimated_video_skew_us")
        if estimate is None:
            continue
        gen = audio.get("estimate_generation")
        if (
            not live
            or type(estimate) is not int
            or type(gen) is not int
            or audio.get("skew_us") is not None
            or gen != video.get("gen")
        ):
            problems.add("ambiguous stripe estimate sample")
            continue
        samples.append(estimate / 1000)
        observed.add(gen)
    if not expected and not diagnostics and not samples and not problems:
        return None, []
    if not expected:
        problems.add("unrequested stripe estimation")
    if not diagnostics or not clocks_valid:
        problems.add("unverified stripe clock history")
    if any(not any(diagnostics.get(gen, ())[:4]) for gen in observed):
        problems.add("no matching estimated units")
    return {
        "active_snapshots": active,
        "direct_snapshots": direct,
        "estimated_snapshots": len(samples),
        "discarded": bool(problems),
        "estimated_only_ms": None if problems else describe(samples),
        "estimated_only_abs_ms": None if problems else describe(abs(v) for v in samples),
    }, sorted(problems)


def summarize(path):
    data, window, samples = (
        json.loads((path / name).read_bytes())
        for name in ("result.json", "window.json", "resources.json")
    )
    proc = data["process"]
    clock = proc["qpc_hz"]
    rows = list(struct.iter_unpack("<5q", (path / "present.bin").read_bytes()))
    times = presentation(rows, clock, proc["started_ns"])
    frames = window["samples"]
    errors = list(data["errors"])
    active = {}
    if not rows or not frames:
        errors.append("no session measurements")
    else:
        first, last = (row[0] * 1_000_000_000 // clock for row in (rows[0], rows[-1]))
        times["span_s"] = round((last - first) / 1e9, 4)
        times["last_submit_s"] = round((last - proc["started_ns"]) / 1e9, 4)
        active = windows(samples, first, last)
        if not active["samples"]:
            errors.append("no resource counters during DXGI submission span")
    if window["elapsed_ms"] < data["seconds"] * 1000 or proc["requested"]:
        errors.append("measurement ended early")
    if window["ended"] or window.get("endings") or window["retries"]:
        errors.append("session terminated")
    if any(s.get("failure") for s in frames):
        errors.append("player failure")
    if any(s.get("network", {}).get(k) for k in NETWORK for s in frames):
        errors.append("media parser or assembler")
    if any(any(s.get("network", {}).get("rejected", [])) for s in frames):
        errors.append("media rejected")
    if any(s.get("audio", {}).get(k) for k in AUDIO if k != "device" for s in frames):
        errors.append("audio continuity")
    if any(s.get("video", {}).get(k) for k in VIDEO for s in frames):
        errors.append("video queue")
    skew = [
        s["audio"]["skew_us"] / 1000
        for s in frames
        if s.get("audio", {}).get("skew_us") is not None
    ]
    arrivals, problems = arrival_analysis(frames)
    errors.extend(problems)
    qa = (data.get("probe") or {}).get("qa_environment", {})
    pairs, problems = stripe_clock_analysis(frames, expected=qa.get("STRIPE_CLOCKS") == "1")
    errors.extend(problems)
    estimates, problems = stripe_estimates(
        frames, expected=qa.get("STRIPE_ESTIMATE") == "1", clocks_valid=not problems
    )
    errors.extend(problems)
    last_frame = frames[-1] if frames else None
    if last_frame and estimates and estimates["discarded"] and last_frame.get("audio"):
        audio = dict(last_frame["audio"])
        audio.pop("estimated_video_skew_us", None)
        audio.pop("estimate_generation", None)
        last_frame = dict(last_frame, audio=audio)
    return {
        **({"stripe_estimates": estimates} if estimates else {}),
        **({"stripe_clock_analysis": pairs} if pairs else {}),
        **({"arrival_analysis": arrivals} if arrivals else {}),
        **({"probe": data["probe"]} if "probe" in data else {}),
        "sha256": data["sha256"],
        "codec": data["mode"],
        "density": data["density"],
        "requested_s": data["seconds"],
        "process_events": proc["events"],
        "first_ready_ms": window["first_ready_ms"],
        "presentation": times,
        "session_samples": len(frames),
        "last": last_frame,
        "keep_awake": data.get("keep_awake", False),
        "lease_samples": dict(Counter(s.get("awake", "unknown") for s in frames)),
        "audio_changes": changes(frames, "audio", AUDIO),
        "video_changes": changes(frames, "video", (*VIDEO, "mediaRecovery")),
        "network_changes": changes(frames, "network", NETWORK),
        "av_clock_ms": describe(skew),
        "audio_windows": audio_windows(frames, data["seconds"]),
        "resources": active,
        "errors": list(dict.fromkeys(errors)),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path", type=Path, nargs="+")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    reports = [summarize(path) for path in args.path]
    args.output.write_text(
        json.dumps(reports, indent=2, ensure_ascii=False) + "\n", encoding="utf8"
    )
    for item in reports:
        print(item["sha256"][:12], item["presentation"]["submissions"], item["errors"])
    return int(any(item["errors"] for item in reports))


if __name__ == "__main__":
    raise SystemExit(main())
