"""Summarize private-desktop DXGI submissions without inferring sparse source frames."""

import argparse
import itertools
import json
import struct
from pathlib import Path

from submissions import intervals_ns, quantiles


def presentation(rows, hz, launch):
    if hz <= 0 or launch is None:
        raise ValueError("missing host clock or application launch time")
    submitted = []
    changed = []
    previous = None
    for ticks, *tokens in rows:
        t = ticks * 1_000_000_000 // hz
        if t < launch or (submitted and submitted[-1] > t):
            raise ValueError("unrelated or non-monotonic clocks")
        if not any(tokens):
            raise ValueError("empty stripe set")
        submitted.append(t)
        # A sparse update can change just one token. Token numbers can restart
        # after renegotiation; never infer losses from gaps or high water marks.
        if previous != tokens:
            changed.append(t)
        previous = tokens
    gaps = [(b - a) / 1e6 for a, b in itertools.pairwise(changed)]
    return {
        "launch_to_submit_ms": (submitted[0] - launch) / 1e6 if submitted else None,
        "submissions": len(submitted),
        "same_as_previous": len(submitted) - len(changed),
        "all_intervals_ms": intervals_ns(submitted),
        "updated_intervals_ms": quantiles(gaps),
        "steps_over_50_ms": sum(gap > 50 for gap in gaps),
        "updated_hz": len(gaps) * 1000 / sum(gaps) if sum(gaps) else None,
    }


def report(path):
    data = json.loads((path / "result.json").read_text(encoding="utf8"))
    process = data.get("process", data)
    rows = struct.iter_unpack("<5q", (path / "present.bin").read_bytes())
    measurements = presentation(rows, process["qpc_hz"], process["started_ns"])
    errors = list(data["errors"])
    if not measurements["submissions"]:
        errors.append("no DXGI submissions")
    return {
        "build": data.get("build", "native"),
        "sha256": data["sha256"],
        "mode": data["mode"],
        "seconds": data["seconds"],
        "errors": errors,
        "source": data.get("source", "LAN"),
        "last": data.get("last"),
        "resources": data["resources"],
        "presentation": measurements,
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("path", type=Path, nargs="+")
    ap.add_argument("--output", type=Path)
    args = ap.parse_args()
    reports = [report(p) for p in args.path]
    encoded = json.dumps(reports, indent=2, ensure_ascii=False) + "\n"
    if args.output:
        args.output.write_text(encoded, encoding="utf8")
    else:
        print(encoded, end="")
    return int(any(r["errors"] for r in reports))


if __name__ == "__main__":
    raise SystemExit(main())
