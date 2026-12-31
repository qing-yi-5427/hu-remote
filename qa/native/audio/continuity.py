"""Validate a whole-session timing journal and summarize later incidents.

The CSV prefix is suitable for exact playout replay (timing.py). Disjoint
incident slices deliberately retain pre-trigger context and are not replays.
"""
import argparse
import itertools
import json
from pathlib import Path

from clock_report import verify
from terminal_ledger import inspect as inspect_terminal
from timing import estimate, read

REASONS = {
    1: "underflow",
    2: "deadline",
    4: "zero_padding",
    8: "over_budget",
}
CAPACITY = 16_384
MAX_WINDOWS = 32
HISTORY = AFTER = 128


def incidents(summary, detail):
    """Confirm event continuity inside each saved window and retain ambiguity."""
    if (len(detail) != summary["incident_rows"] or not 0 <= summary["windows"] <= MAX_WINDOWS
            or len(detail) > MAX_WINDOWS * (HISTORY + AFTER + 1)):
        raise ValueError("invalid incident count")
    trace = []
    windows = 0
    last = 0
    for window, entries in itertools.groupby(detail, key=lambda r: r["window"]):
        windows += 1
        rows = list(entries)
        if window != windows or len(rows) > HISTORY + AFTER + 1:
            raise ValueError("invalid incident window")
        first = rows[0]["sequence"]
        if (first <= last or rows[-1]["sequence"] > summary["rows"]
                or any(i != row["sequence"] for i, row in enumerate(rows, first))):
            raise ValueError("missing or reordered incident rows")
        last = rows[-1]["sequence"]
        triggered = [r for r in rows if r["reason"]]
        if (not triggered or triggered[0]["sequence"] - first > HISTORY
                or last != min(triggered[0]["sequence"] + AFTER, summary["rows"])):
            raise ValueError("incomplete trigger context")
        for trigger in triggered:
            if trigger["reason"] & ~sum(REASONS):
                raise ValueError("unknown discontinuity")
            local = [r for r in rows if r["revision"] == trigger["revision"]]
            before = [r for r in local if r["sequence"] < trigger["sequence"]]
            after = [r for r in local if r["sequence"] > trigger["sequence"]]
            received = next((r for r in reversed(before) if r["kind"] == "A"), None)
            next_packet = next((r for r in after if r["kind"] == "A"), None)
            prior_tick = next((r for r in reversed(before) if r["kind"] == "R"), None)
            trace.append({
                "window": window,
                "event": trigger["kind"],
                "reasons": [name for bit, name in REASONS.items() if trigger["reason"] & bit],
                "at_us": trigger["at_us"],
                "padding": trigger["padding"],
                "queue": trigger["queued"],
                "target": trigger["reserve"],
                "last_input_us_ago": (trigger["at_us"] - received["reference_us"] if received else None),
                "next_input_in_us": (next_packet["reference_us"] - trigger["at_us"] if next_packet else None),
                "next_dispatch_delay_us": (next_packet["at_us"] - next_packet["reference_us"]
                                           if next_packet else None),
                "since_previous_event_us": (trigger["at_us"] - prior_tick["at_us"] if prior_tick else None),
                "following_queue": [(r["at_us"] - trigger["at_us"], r["queued"], r["padding"])
                                    for r in after if r["kind"] == "R"][:4],
            })
    if windows != summary["windows"] or len(trace) + summary["omitted_triggers"] != summary["triggers"]:
        raise ValueError("trigger totals do not match")
    return trace


def validate(summary, prefix, detail):
    if summary.get("schema") != 1 or summary.get("complete") is not True:
        raise ValueError("unavailable or incomplete writer journal")
    if (summary["prefix_rows"] != len(prefix)
            or summary["prefix_rows"] != min(summary["rows"], CAPACITY)):
        raise ValueError("invalid replay prefix")
    if not summary["authorized_audio"] or not summary["device_events"]:
        raise ValueError("no audio or render observations")
    if summary["played"] > summary["rendered"] or summary["rescued"] + summary["expired"] > summary["waits"]:
        raise ValueError("inconsistent endpoint counters")
    if len(prefix) == summary["rows"]:
        # Verify complete clips against an independent Python reduction.
        recorded = estimate(prefix)
        checks = {
            "authorized_audio": recorded["arrivals"],
            "device_events": recorded["device_events"],
            "interrupted_samples_after_start": recorded["interrupted_samples_after_start"],
            "zero_padding_events": sum(r["padding"] == 0 and r["buffer"] > 0 for r in prefix
                                       if r["kind"] in ("D", "R", "T")),
            **recorded["endpoint_wait"],
        }
        if any(summary[k] != value for k, value in checks.items()):
            raise ValueError("whole-session and prefix reductions disagree")
    return incidents(summary, detail)


def analyze(path):
    name = path.stem
    if not name.startswith("continuity-") or not name[11:].isdecimal():
        raise ValueError("expected continuity-N.json")
    index = name[11:]
    summary = json.loads(path.read_text(encoding="utf-8"))
    rows = read(path.with_name(f"audio-{index}.csv"))
    detail = read(path.with_name(f"incidents-{index}.csv"))
    events = validate(summary, rows, detail)
    clocks = verify(summary, rows) if "clocks" in summary else None
    terminal = inspect_terminal(summary, rows)
    return {
        **({"terminal": terminal} if terminal is not None else {}),
        "clock_validation": clocks,
        "summary": summary,
        "prefix_covers_entire_session": summary["rows"] == len(rows),
        "interrupted_ms": summary["interrupted_samples_after_start"] / 48,
        "events": events,
    }


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("summary", type=Path, nargs="+")
    cli.add_argument("--terminal", action="store_true",
                     help="require a complete muted ledger from the closing worker")
    args = cli.parse_args()
    rejected = False
    for path in args.summary:
        output = analyze(path)
        if args.terminal:
            output = output.get("terminal")
            rejected |= not output or not output["closed_muted_ledger"]
        print(path.name, json.dumps(output, ensure_ascii=False, indent=2))
    if rejected:
        raise SystemExit(1)
