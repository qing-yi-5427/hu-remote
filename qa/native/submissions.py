"""Check GPU submissions against 60 Hz loopback AVC fixture send times.

The sender timestamps the last packet of each frame. The receiver records
successful D3D submissions, which do not establish monitor scanout.
"""

import argparse
import itertools
import json
import math
import struct
from pathlib import Path


def quantiles(values):
    points = sorted(values)
    if not points:
        return None
    return {
        "n": len(points),
        "min": points[0],
        "max": points[-1],
        **{f"p{n}": points[math.ceil(n * len(points) / 100) - 1] for n in (50, 95, 99)},
    }


def intervals_ns(points):
    return quantiles((b - a) / 1e6 for a, b in itertools.pairwise(points))


def inspect_rows(rows, sent, stripes, hz, launch):
    """This fixture emits consecutive tokens starting at one, with no sparse frames."""
    if stripes not in (1, 4) or hz <= 0 or not sent:
        raise ValueError("missing clock or unsupported stripe geometry")
    seen = {}
    mixed = duplicates = out_of_order = 0
    previous = -1
    for ticks, *tokens in rows:
        index = (tokens[0] - 1) // stripes
        expected = [index * stripes + s + 1 for s in range(stripes)] + [0] * (4 - stripes)
        if not 0 <= index < len(sent) or tokens != expected:
            mixed += 1
            continue
        if index < previous:
            out_of_order += 1
        previous = index
        if index in seen:
            duplicates += 1
            continue
        seen[index] = ticks * 1_000_000_000 // hz
    first = next(iter(seen.values()), None)
    result = {
        "sent": len(sent),
        "unique": len(seen),
        "repeated": duplicates,
        "invalid": mixed,
        "reversed": out_of_order,
        "missing": len(sent) - len(seen),
        "missing_pct": 100 * (len(sent) - len(seen)) / len(sent),
        "launch_to_submit_ms": (first - launch) / 1e6 if first is not None and launch else None,
        "send_interval_ms": intervals_ns(sent),
    }
    # Keep startup in the full population. Separately show the same steady
    # slice on both sides, indexed by the source sequence, including gaps.
    for label, start in [("all", 0), ("after_first_second", 60)]:
        pairs = [(n, t) for n, t in seen.items() if n >= start]
        result[label] = {
            "interval_ms": intervals_ns([t for _, t in pairs]),
            "sent_to_submit_ms": quantiles((t - sent[n]) / 1e6 for n, t in pairs),
        }
    return result


def report(path, hz=None):
    raw = json.loads((path / "result.json").read_text(encoding="utf8"))
    peer = json.loads((path / "peer.json").read_text(encoding="utf8"))
    errors = list(raw["errors"])
    if raw["source"] != "loopback" or raw["mode"] != "h264" or len(peer["sessions"]) != 1:
        raise ValueError("requires one loopback H.264 session")
    if peer["sessions"][0]["offers"] != 1:
        raise ValueError("ambiguous token sequence across negotiations")
    rate = raw.get("qpc_hz") or hz
    if not rate:
        raise ValueError("missing QPC frequency")
    rows = struct.iter_unpack("<5q", (path / "present.bin").read_bytes())
    value = inspect_rows(rows, peer["sent_ns"], peer["stripes"], rate, raw.get("started_ns"))
    if any(value[k] for k in ("reversed", "invalid", "missing")):
        errors.append("incomplete or out-of-order stripe sets")
    if value["sent"] != raw["seconds"] * 60:
        errors.append("source duration mismatch")
    return dict(
        build=raw["build"],
        mode=raw["mode"],
        sha256=raw["sha256"],
        errors=errors,
        media_sha256=peer["media_sha256"],
        size=peer["size"],
        stripes=peer["stripes"],
        **value,
        resources=raw["resources"],
        steady_resources=raw.get("steady_resources"),
    )


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("path", type=Path, nargs="+")
    ap.add_argument("--qpc-hz", type=int, help="for older logs without frequency")
    ap.add_argument("--output", type=Path)
    args = ap.parse_args()
    runs = [report(path, args.qpc_hz) for path in args.path]
    if len({(r["media_sha256"], r["stripes"], tuple(r["size"]), r["sent"]) for r in runs}) != 1:
        ap.error("unequal source dimensions, count, stripes or media content")
    data = json.dumps(runs, indent=2) + "\n"
    if args.output:
        args.output.write_text(data, encoding="utf8")
    else:
        print(data, end="")
    return int(any(r["errors"] for r in runs))


if __name__ == "__main__":
    raise SystemExit(main())
