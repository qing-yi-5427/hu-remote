"""Count observed sender-report coverage, keeping each pipeline stage separate.

Network, commit and audio counters update independently. Snapshot timestamps
are observation times only. Do not infer a report time, map an adjacent
source, or infer dropped frames by subtracting counters across stages.
"""
import argparse
import json
from pathlib import Path

COLUMNS = ("sender_reports", "media_units", "correlated_units")
COMMITS = ("commits", "first_correlated_commits", "correlated_commits")


def integer(value):
    if type(value) is not int or value < 0:
        raise ValueError("missing or invalid counter")
    return value


def coverage(total, mapped):
    if not 0 <= mapped <= total:
        raise ValueError("mapped count outside observation range")
    return {"total": total, "mapped": mapped, "fraction": mapped / total if total else None}


def summarize(window):
    if integer(window.get("retries")):
        raise ValueError("a single run without retries is required")
    video = [s for s in window["samples"] if s.get("video")]
    if not video:
        raise ValueError("no video samples")
    streams = {(integer(s["video"].get("gen")), integer(s["video"].get("stripes")))
               for s in video}
    if len(streams) != 1:
        raise ValueError("mixed video generations or stripe counts")
    generation, stripes = streams.pop()
    if not 1 <= stripes <= 4:
        raise ValueError("invalid stripe count")
    count = stripes + 1
    observed = [None] * count
    unmapped = [0] * count
    previous = [(0, 0, 0)] * count
    committed = (0, 0, 0)
    last_time = network_time = None
    for row in video:
        now = integer(row.get("t"))
        if last_time is not None and now < last_time:
            raise ValueError("snapshot time moved backwards")
        last_time = now
        current = tuple(integer(row["video"].get(key)) for key in COMMITS)
        n, first, any_stripe = (a - b for a, b in zip(current, committed, strict=True))
        if not 0 <= first <= n or not 0 <= any_stripe <= n:
            raise ValueError("commit counters regressed or exceeded the interval")
        committed = current
        if "network" not in row:
            continue
        network_time = now
        columns = [row["network"].get(key) for key in COLUMNS]
        if any(not isinstance(c, list) or len(c) != 5 for c in columns):
            raise ValueError("expected audio and four video counters")
        for i, counters in enumerate(zip(*columns, strict=True)):
            reports, units, mapped = map(integer, counters)
            if i >= count:
                if any(counters):
                    raise ValueError("unnegotiated source has data")
                continue
            prior_reports, prior_units, prior_mapped = previous[i]
            if (reports < prior_reports or (mapped and not reports)
                    or not 0 <= mapped - prior_mapped <= units - prior_units):
                raise ValueError("invalid per-source interval")
            if observed[i] is not None:
                unmapped[i] += (units - prior_units) - (mapped - prior_mapped)
            elif reports:
                observed[i] = now
            previous[i] = counters
    if network_time is None:
        raise ValueError("no transport counters")
    sources = [{
        "source": "audio" if i == 0 else f"video_{i - 1}",
        "reports": reports,
        "first_report_seen_ms": observed[i],
        "units": coverage(units, mapped),
        "unmapped_after_first_observation": unmapped[i] if reports else None,
    } for i, (reports, units, mapped) in enumerate(previous)]
    n, first, any_stripe = committed
    return {
        "generation": generation,
        "latest_video_sample_ms": last_time,
        "latest_network_sample_ms": network_time,
        "sources": sources,
        "first_stripe_in_group": coverage(n, first),
        "committed_stripe": coverage(n, any_stripe),
    }


def analyze(path, journal=None):
    result = summarize(json.loads(path.read_text(encoding="utf-8")))
    if journal is not None:
        from continuity import analyze as validate

        if path.parent.resolve() != journal.parent.resolve():
            raise ValueError("window and journal must be from the same run")
        record = validate(journal)
        summary = record["summary"]
        clocks = summary.get("clocks")
        if clocks is None or not clocks["single_revision"]:
            raise ValueError("expected a single revision with clock observations")
        n = clocks["video_observations"]
        result["audio_worker"] = {
            "validation": record["clock_validation"],
            "audio": coverage(summary["authorized_audio"], clocks["mapped_audio"]),
            "video": coverage(n, clocks["mapped_video"]),
            "valid_skew": coverage(n, clocks["valid_video_skews"]),
        }
    return result


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("window", type=Path, help="QA window.json")
    cli.add_argument("--journal", type=Path, help="same run's continuity-N.json")
    args = cli.parse_args()
    print(json.dumps(analyze(args.window, args.journal), indent=2))
