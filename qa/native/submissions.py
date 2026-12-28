"""Check GPU submissions against fixed-rate loopback AVC or HEVC fixture send times.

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


def picture_rate(peer):
    # Older captures used the original 60 Hz sender without SRs.
    rate = peer.get("video_hz", 60)
    if type(rate) is not int or rate not in (30, 60, 90, 120, 144):
        raise ValueError("unsupported picture rate")
    return rate


def source_errors(session, peer, seconds):
    rate = picture_rate(peer)
    count = rate * seconds
    problems = []
    if "video_hz" in peer:
        sr = peer.get("sender_reports")
        if (
            type(sr) is not bool
            or rate != session.get("videoHz")
            or session.get("videoClockHz") != (24000 if sr else 90000)
            or session.get("audioPackets") != seconds * 100
            or session.get("audioSenderReports", 0) != (seconds if sr else 0)
            or session.get("videoSenderReports", 0) != (seconds * peer["stripes"] if sr else 0)
        ):
            problems.append("missing or inconsistent source clocks")
    if (
        session["offers"] != 1
        or session.get("stripes") != peer["stripes"]
        or [session.get("width"), session.get("height")] != list(peer["size"])
    ):
        problems.append("HP negotiation or geometry mismatch")
    if session.get("rejectedFeedback") or session.get("acks") != peer["stripes"] * count:
        problems.append("invalid or incomplete HP feedback")
    if (
        not session.get("workerStopped")
        or session.get("phase") != "media-complete"
        or session["frames"] != count
        or len(peer["sent_ns"]) != count
    ):
        problems.append("incomplete or invalid media")
    return problems


def inspect_rows(rows, sent, stripes, hz, launch, video_hz=60, clicks=None, *, sending=None):
    """This fixture emits consecutive tokens starting at one, with no sparse frames."""
    if video_hz <= 0 or stripes not in (1, 4) or hz <= 0 or not sent:
        raise ValueError("missing clock or unsupported stripe geometry")
    seen = {}
    mixed = duplicates = out_of_order = 0
    if any(b <= a for a, b in itertools.pairwise(sent)):
        raise ValueError("non-increasing send clock")
    if sending is not None and (
        len(sending) != len(sent)
        or any(
            type(start) is not int or not (sent[i - 1] if i else launch or 0) <= start <= sent[i]
            for i, start in enumerate(sending)
        )
    ):
        raise ValueError("invalid or overlapping last-packet send brackets")
    previous = last_tick = -1
    for ticks, *tokens in rows:
        if ticks < last_tick:
            raise ValueError("non-monotonic submission clock")
        last_tick = ticks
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
        "video_hz": video_hz,
        "sent": len(sent),
        "actual_send_hz": (len(sent) - 1) * 1e9 / (sent[-1] - sent[0]) if len(sent) > 1 else None,
        "source_gaps_over_two_periods": sum(
            (b - a) * video_hz > 2_000_000_000 for a, b in itertools.pairwise(sent)
        ),
        "unique": len(seen),
        "repeated": duplicates,
        "invalid": mixed,
        "reversed": out_of_order,
        "missing": len(sent) - len(seen),
        "missing_pct": 100 * (len(sent) - len(seen)) / len(sent),
        "launch_to_submit_ms": (first - launch) / 1e6 if first is not None and launch else None,
        "send_interval_ms": intervals_ns(sent),
    }
    if sending is not None:
        result["send_duration_ms"] = quantiles(
            (end - start) / 1e6 for start, end in zip(sending, sent)
        )
    if clicks is not None:
        from hp_clicks.timing import pairs

        data, expected = clicks
        result["clicks"], result["click_errors"] = pairs(data, sent, seen, expected, quantiles)
    # Keep startup in the full population. Separately show the same steady
    # slice on both sides, indexed by the source sequence, including gaps.
    for label, start in [("all", 0), ("after_first_second", video_hz)]:
        pairs = [(n, t) for n, t in seen.items() if n >= start]
        result[label] = {
            "interval_ms": intervals_ns([t for _, t in pairs]),
            "submit_gaps_over_two_periods": sum(
                (b - a) * video_hz > 2_000_000_000 for (_, a), (_, b) in itertools.pairwise(pairs)
            ),
            "sent_to_submit_ms": quantiles((t - sent[n]) / 1e6 for n, t in pairs),
            "early_submission_count": sum(t < sent[n] for n, t in pairs),
        }
        if sending is not None:
            result[label].update(
                sending_to_submit_ms=quantiles((t - sending[n]) / 1e6 for n, t in pairs),
                submitted_during_send=sum(sending[n] <= t < sent[n] for n, t in pairs),
                submitted_before_send=sum(t < sending[n] for n, t in pairs),
            )
    return result


def timing_errors(result):
    summary = result["all"]
    problems = []
    if summary.get("submitted_before_send"):
        problems.append("submission precedes last-packet send start")
    if summary["early_submission_count"] > summary.get("submitted_before_send", 0):
        problems.append("submission precedes sender completion timestamp")
    return problems


def native_samples(window, peer, raw):
    videos = [s["video"] for s in window.get("samples", []) if s.get("video")]
    backends = sorted({v.get("backend") or "unknown" for v in videos})
    problems = []
    if (
        not videos
        or "unknown" in backends
        or any(
            v["codec"].lower() != raw["mode"]
            or tuple(v["pixels"]) != tuple(peer["size"])
            or v["stripes"] != peer["stripes"]
            for v in videos
        )
    ):
        problems.append("missing or inconsistent native video samples")
    if raw.get("driver_enabled") is False and any(b.startswith("nvdec") for b in backends):
        problems.append("NVDEC used with driver disabled")
    if window.get("retries") or window.get("endings"):
        problems.append("unexpected reconnect or premature termination")
    return backends, problems


def report(path, hz=None):
    raw = json.loads((path / "result.json").read_text(encoding="utf8"))
    peer = json.loads((path / "peer.json").read_text(encoding="utf8"))
    errors = list(raw["errors"])
    if (
        raw["source"] != "loopback"
        or raw["mode"] not in ("h264", "hevc")
        or len(peer["sessions"]) != 1
    ):
        raise ValueError("requires one loopback H.264 or HEVC session")
    if peer["sessions"][0]["offers"] != 1:
        raise ValueError("ambiguous token sequence across negotiations")
    errors.extend(
        e for e in source_errors(peer["sessions"][0], peer, raw["seconds"]) if e not in errors
    )
    if raw["mode"] == "hevc" and (
        not peer.get("hevc_vui") or raw.get("hevc_vui") != peer["hevc_vui"]
    ):
        errors.append("missing or inconsistent HEVC VUI")
    backends = None
    if raw["build"] == "native" and (raw["mode"] == "hevc" or "backends" in raw):
        window = json.loads((path / "window.json").read_text(encoding="utf8"))
        backends, problems = native_samples(window, peer, raw)
        errors.extend(e for e in problems if e not in errors)
        if raw.get("backends", backends) != backends:
            errors.append("backend report mismatch")
    video_hz = picture_rate(peer)
    if raw.get("video_hz", 60) != video_hz or raw.get("sender_reports", False) != peer.get(
        "sender_reports", False
    ):
        errors.append("report does not match sender clocks")
    rate = raw.get("qpc_hz") or hz
    if not rate:
        raise ValueError("missing QPC frequency")
    rows = struct.iter_unpack("<5q", (path / "present.bin").read_bytes())
    count = raw.get("clicks", 0)
    if type(count) is not int or not 0 <= count <= 1024 or bool(count) != ("clicks" in peer):
        raise ValueError("inconsistent click fixture")
    value = inspect_rows(
        rows,
        peer["sent_ns"],
        peer["stripes"],
        rate,
        raw.get("started_ns"),
        video_hz,
        clicks=(peer["clicks"], count) if count else None,
        sending=peer.get("sending_ns"),
    )
    errors.extend(e for e in timing_errors(value) if e not in errors)
    errors.extend(value.pop("click_errors", []))
    if count and (
        raw["build"] not in ("reference", "native")
        or raw["mode"] != "h264"
        or peer["size"] != [3840, 2160]
        or peer["stripes"] != 4
        or value["clicks"]["focus_notifications"] is not (raw["build"] == "native")
    ):
        errors.append("inconsistent private click driver or media")
    if any(value[k] for k in ("reversed", "invalid", "missing")):
        errors.append("incomplete or out-of-order stripe sets")
    if value["launch_to_submit_ms"] is not None and value["launch_to_submit_ms"] < 0:
        errors.append("submission precedes launch")
    return dict(
        build=raw["build"],
        mode=raw["mode"],
        sha256=raw["sha256"],
        probe=raw.get("probe"),
        errors=errors,
        media_sha256=peer["media_sha256"],
        hevc_vui=peer.get("hevc_vui"),
        acks=peer["sessions"][0].get("acks"),
        sender_reports=peer.get("sender_reports", False),
        driver_enabled=raw.get("driver_enabled"),
        backends=backends,
        interactive=raw.get("interactive"),
        initial_codec=raw.get("initial_codec"),
        requested_codec=raw.get("requested_codec"),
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
    if (
        len(
            {
                (
                    r["mode"],
                    r["media_sha256"],
                    r["stripes"],
                    tuple(r["size"]),
                    r["sent"],
                    r["video_hz"],
                    r["sender_reports"],
                    "send_duration_ms" in r,
                    r.get("clicks", {}).get("requested", 0),
                    json.dumps(r["hevc_vui"], sort_keys=True),
                )
                for r in runs
            }
        )
        != 1
    ):
        ap.error("unequal source dimensions, count, clocks, stripes or media content")
    data = json.dumps(runs, indent=2) + "\n"
    if args.output:
        args.output.write_text(data, encoding="utf8")
    else:
        print(data, end="")
    return int(any(r["errors"] for r in runs))


if __name__ == "__main__":
    raise SystemExit(main())
