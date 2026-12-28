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


def evidence(window, record):
    """Allowlist only numeric aggregate fields from one muted, continuous run."""
    from drift import analyze as drift

    if not record["summary"]["clocks"]["continuous"]:
        raise ValueError("interrupted audio has no continuous clock evidence")
    if "terminal" in record and not record["terminal"]["closed_muted_ledger"]:
        raise ValueError("unverified closing worker")
    snapshots = drift(window)
    last = last_audio(window)
    if not closes(record["summary"], snapshots, last):
        raise ValueError("snapshot and journal do not close the same PCM ledger")
    return aggregate(record, snapshots, last["queue"])


def worker_evidence(window, record):
    """Verify a worker cut independently of earlier, asynchronous UI polls."""
    from drift import analyze as drift

    tail = record.get("terminal")
    if not tail or not tail["closed_muted_ledger"]:
        raise ValueError("a verified terminal ledger is required")
    snapshots = drift(window, terminal=tail)
    return {
        **aggregate(record, snapshots, tail["pcm"]["queued"]),
        "terminal": tail,
        "window_to_terminal": snapshots["window_to_terminal"],
    }


def last_audio(window):
    return next(r["audio"] for r in reversed(window["samples"])
                if r.get("audio", {}).get("decoded", 0))


def closes(s, snapshots, last):
    return (s["authorized_audio"] * 480 == s["played"] + last["queue"]
            and s["authorized_audio"] == last["decoded"]
            and s["rendered"] == last["silent"]
            and s["rendered"] - s["played"] == snapshots["mute_offset_samples"])


def aggregate(record, snapshots, final_queue):
    s = record["summary"]
    clocks = s["clocks"]
    counts = (
        "rows", "prefix_rows", "device_events", "authorized_audio", "starts",
        "played", "rendered", "underflows", "lost", "interrupted_samples_after_start",
        "zero_padding_events", "waits", "rescued", "expired", "empty", "over_budget",
        "max_wait_us", "triggers", "omitted_triggers",
    )
    trends = ("input_ppm", "endpoint_ppm", "queue_ppm", "skew_ppm")
    distributions = ("skew_histogram_step_us", "skew_outside_histogram", "max_abs_skew_us",
                     "skew_abs_us", "skew_signed_us")
    snapshot_fields = ("active_samples", "elapsed_s", "mute_offset_samples", "valid_skews",
                       "decoded_vs_wall_ppm", "submitted_vs_wall_ppm", "queue_ppm", "skew_ppm")
    return {
        "session": {
            **{k: integer(s[k]) for k in counts},
            "final_queue_pairs": integer(final_queue) if final_queue is not None else None,
            "csv_covers_full_session": record["prefix_covers_entire_session"],
        },
        "aggregate": {k: clocks[k] for k in trends + distributions},
        "independent_snapshot_fit": {k: snapshots[k] for k in snapshot_fields},
    }


def diagnostic(window, record, journal):
    """Export a failed terminal comparison without claiming final closure."""
    from drift import analyze as drift
    from fixed_projection import project as single_hold
    from low_water import project
    from occupancy import analyze as occupancy

    s = record["summary"]
    if not s["clocks"]["continuous"]:
        raise ValueError("interrupted clock")
    buckets = occupancy(journal)
    if "ledger" not in buckets:
        raise ValueError("incomplete mixer ledger")
    snapshots = drift(window)
    last = last_audio(window)
    verified = closes(s, snapshots, last)
    report = aggregate(record, snapshots, last["queue"] if verified else None)
    report["terminal_comparison"] = {
        "same_pcm_ledger": verified,
        "last_window_decoded": integer(last["decoded"]),
        "last_window_silent": integer(last["silent"]),
        "last_window_queue": integer(last["queue"]),
        "authorized_minus_last_decoded": s["authorized_audio"] - last["decoded"],
        "journal_pending_minus_last_queue_pairs": (
            buckets["ledger"]["final_pending_pairs_including_unobserved_tail"] - last["queue"]
        ),
    }
    h = s["water"]
    report["mixer"] = {
        "first_valid_us": integer(h["bins"][0]["from_us"]),
        "partial_tail_us": integer(h["last_at_us"] - h["bins"][-1]["from_us"]),
        **buckets,
    }
    report["quarter_hz_projection"] = project(s["water"], quarter=True)
    report["single_hold_projection"] = single_hold(s["water"])
    return report


def analyze(path, journal=None, *, include_evidence=False, passive_diagnostic=False,
            terminal_evidence=False):
    window = json.loads(path.read_text(encoding="utf-8"))
    result = summarize(window)
    modes = sum((include_evidence, passive_diagnostic, terminal_evidence))
    if modes > 1:
        raise ValueError("choose a single evidence mode")
    if modes and journal is None:
        raise ValueError("a complete journal is required for evidence")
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
        if include_evidence:
            result.update(evidence(window, record))
        if passive_diagnostic:
            result.update(diagnostic(window, record, journal))
        if terminal_evidence:
            result.update(worker_evidence(window, record))
    return result


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("window", type=Path, help="QA window.json")
    cli.add_argument("--journal", type=Path, help="same run's continuity-N.json")
    cli.add_argument("--evidence", action="store_true", help="include verified muted PCM totals")
    cli.add_argument("--passive-diagnostic", action="store_true",
                     help="also report watermarks and projections, exit 1 on a terminal mismatch")
    cli.add_argument("--terminal-evidence", action="store_true",
                     help="require a verified closing worker and reconcile the preceding window")
    args = cli.parse_args()
    report = analyze(args.window, args.journal, include_evidence=args.evidence,
                     passive_diagnostic=args.passive_diagnostic, terminal_evidence=args.terminal_evidence)
    print(json.dumps(report, indent=2, allow_nan=False))
    if args.passive_diagnostic and not report["terminal_comparison"]["same_pcm_ledger"]:
        raise SystemExit(1)
