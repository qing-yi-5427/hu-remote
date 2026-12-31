"""Replay time-only CSV from QA with the same received frames and device reads.

Never loads media. Numeric values are microseconds or 48 kHz stereo pairs.
Replaying consumption requests does not model a different WASAPI driver.
"""
import argparse
import csv
import itertools
import json
import math
from pathlib import Path


def summary(series):
    if not series:
        return None
    series = sorted(series)
    return dict(n=len(series), maximum=series[-1], **{
        f"p{n}": series[math.ceil(len(series) * n / 100) - 1] for n in [50, 95, 99]
    })


def read(path):
    with path.open(newline="", encoding="utf-8") as stream:
        return [{k: v if k == "kind" else int(v) if v else None for k, v in row.items()}
                for row in csv.DictReader(stream)]


def control(samples):
    """Report bounded TCP estimates. Repeated reads may share an estimate."""
    estimates = [row["estimate_us"] for row in samples if row["estimate_us"]]
    lows = [row["minimum_us"] for row in samples
            if 0 < row["minimum_us"] < 2**32 - 1]
    floor = min(lows, default=None)
    peak = max(estimates, default=None)
    return {
        "samples": len(samples),
        "distinct_estimates": len(set(estimates)),
        "minimum_us": floor,
        "peak_estimate_us": peak,
        "span_us": max(estimates) - min(estimates) if estimates else None,
        "rise_us": max((max(b - a, 0) for a, b in itertools.pairwise(estimates)), default=None),
    }


def reserve(variation_us):
    # Six AAC units cover 50 ms from first to last arrival.
    if variation_us > 70_000:
        return 4800
    if variation_us > 50_000:
        return 3840
    return 2880


def replay(rows, initial=2880, match=False, adaptive=False):
    queue = 0
    playing = False
    target = initial
    played = rendered = errors = discarded = 0
    first = first_packet = started_at = first_missing = None
    revision = None
    for r in rows:
        if r["revision"] != revision:
            revision = r["revision"]
            queue = 0
            target = initial
            playing = False
        if r["kind"] == "A":
            first_packet = first_packet or r
            if adaptive and not playing:
                target = max(target, reserve(max(r["variation_us"], r["max_gap_us"] - 10_000)))
            for _ in range(1 + min(r["lost"], 50)):
                queue += 480
                if queue > 12_000:
                    discarded += queue - target
                    queue = target
        if r["kind"] not in ("R", "D", "T"):
            continue
        count = r["rendered"] - rendered
        rendered = r["rendered"]
        if count < 0:
            raise ValueError("counter rollover or out-of-order rows")
        while count:
            n = min(count, 480)
            playing = playing or queue >= target
            if playing and queue < n:
                errors += 1
                first_missing = first_missing or r
                target = min(target + 960, 4800)
                playing = False
            if playing:
                queue -= n
                played += n
                first = first or r
                started_at = started_at or target // 48
            count -= n
        if match and (queue, played, errors) != (r["queued"], r["played"], r["underflows"]):
            raise ValueError(f"Playback diverged at {r['at_us']} us, "
                             f"expected queue={queue} played={played} underruns={errors}")
    return {"underflows": errors, "dropped": discarded,
            "initial_ms": started_at, "played": played, "queued": queue,
            "first_underflow_us": (first_missing["at_us"] - first_packet["reference_us"]
                                    if first_missing else None),
            "first_submit_us": first["at_us"] - first_packet["reference_us"] if first else None}


def immediate_pulls(rows):
    """Restore the device pulls hidden by a deferred release.

    Count frames removed by the engine since the previous observation.
    Padding is observed before this release. The next baseline reading
    would have filled all space immediately, including the skipped pulls.
    """
    result = []
    previous = revision = None
    written = requested = 0
    for row in rows:
        if row["kind"] not in ("R", "D", "T"):
            result.append(row)
            continue
        before = row["padding"]
        size = row["buffer"]
        if row["revision"] != revision:
            revision, previous = row["revision"], size
        consumed = previous - before
        released = row["rendered"] - written
        written = row["rendered"]
        if consumed < 0 or released < 0 or before + released > size:
            raise ValueError("invalid endpoint padding, reset or release order")
        previous = before + released
        requested += consumed
        result.append(dict(row, rendered=requested))
    return result


def interrupted_samples(renders):
    """Measure output slots not backed by PCM after media has started."""
    playing = False
    skipped = previous_written = previous_played = 0
    revision = None
    for entry in renders:
        if revision != entry["revision"] or entry.get("decoder_us") is not None:
            playing = False
            revision = entry["revision"]
        written = entry["rendered"] - previous_written
        played = entry["played"] - previous_played
        if not 0 <= played <= written:
            raise ValueError("invalid output timeline")
        if playing:
            skipped += written - played
        playing |= played > 0
        previous_written = entry["rendered"]
        previous_played = entry["played"]
    return skipped


def first_stream_clock(renders):
    """Estimate first queued media on the device clock, including prefill."""
    first = renders[0]
    cursor = first["buffer"]
    submitted = 0
    marker = None
    latency = []
    heard = None
    for r in renders:
        if r["revision"] != first["revision"]:
            break
        device_queue = r["position"] + r["padding"]
        cursor = max(cursor, device_queue)
        if r["played"] and marker is None:
            marker = cursor
        if marker is not None and r["position"] >= marker and heard is None:
            heard = r["at_us"] - round((r["position"] - marker) * 1_000_000 / 48_000)
        if r["position"]:
            latency.append(round((cursor - device_queue) * 1_000_000 / 48_000))
        cursor += r["rendered"] - submitted
        submitted = r["rendered"]
    return heard, summary(latency)


def estimate(rows):
    audio = [r for r in rows if r["kind"] == "A"]
    video = [r for r in rows if r["kind"] == "V"]
    events = [r for r in rows if r["kind"] == "R"]
    renders = [r for r in rows if r["kind"] in ("R", "D", "T")]
    if not audio or not renders:
        raise ValueError("No authorized audio or render observations")
    played = next((r for r in renders if r["played"]), None)
    before = [r for r in audio if played and r["at_us"] <= played["at_us"]]
    first = audio[0]["reference_us"]
    heard, mixer = first_stream_clock(renders)
    gaps = [b["reference_us"] - a["reference_us"] for a, b in itertools.pairwise(audio)
            if a["revision"] == b["revision"]]
    data = {
        "arrivals": len(audio), "renders": len(renders), "device_events": len(events),
        "first_audio_minus_video_us": first - video[0]["at_us"] if video else None,
        "before_gate_packets": max(0, audio[0]["packets"] - 1),
        "first_submit_after_arrival_us": played["at_us"] - first if played else None,
        "first_device_play_after_arrival_us": heard - first if heard is not None else None,
        "lead_beyond_padding_us": mixer,
        "before_play": {k: before[-1][k] for k in ("packets", "max_gap_us", "variation_us")} if before else None,
        "gap_us": summary(gaps),
        "dispatch_us": summary([r["at_us"] - r["reference_us"] for r in audio]),
        "device_padding": summary([r["padding"] for r in renders]),
        "zero_padding_events": sum(r["padding"] == 0 for r in renders),
        "interrupted_samples_after_start": interrupted_samples(renders),
        "clock_step_us": summary([b["clock_us"] - a["clock_us"] for a, b in itertools.pairwise(events)
                                  if a["revision"] == b["revision"]]),
        "skew_us": summary([r["skew_us"] for r in renders if r["skew_us"] is not None]),
        "underflows_us": [b["at_us"] - first for a, b in itertools.pairwise(renders)
                          if a["underflows"] < b["underflows"]],
        "reserve_ms": sorted({r["reserve"] // 48 for r in renders}),
    }
    data["startup"] = [
        {k: r[k] for k in ("prepare_us", "decoder_us", "activate_us", "initialize_us", "start_us", "mmcss")}
        for r in renders if r.get("decoder_us") is not None
    ]
    if "waits" in renders[-1]:
        data["endpoint_wait"] = {k: renders[-1][k] for k in
                                 ("waits", "rescued", "expired", "empty", "over_budget", "max_wait_us")}
    data["queued_us"] = summary([round(r["queued"] * 1_000_000 / 48_000) for r in events])
    data["correlated_video"] = sum(r["sr"] for r in video)
    data["video_commits"] = len(video)
    return data


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logs", type=Path, nargs="+")
    checks = parser.add_mutually_exclusive_group()
    checks.add_argument("--adaptive", action="store_true",
                        help="require sample-exact agreement with measured startup reserve")
    checks.add_argument("--legacy", action="store_true",
                        help="require sample-exact agreement with the initial 60 ms adaptive ring")
    args = parser.parse_args()
    for path in args.logs:
        rows = read(path)
        info = estimate(rows)
        if path.name.startswith("audio-"):
            sidecar = path.with_name(path.name.replace("audio-", "control-", 1))
            if sidecar.exists():
                info["handshake_rtt"] = control(read(sidecar))
        baseline = immediate_pulls(rows)
        info["replay_at_ms"] = {n: replay(baseline, n * 48, args.legacy and n == 60) for n in (60, 80, 100)}
        info["adaptive_immediate"] = replay(baseline, adaptive=True)
        info["adaptive_recorded"] = replay(rows, match=args.adaptive, adaptive=True)
        first_written = info["adaptive_recorded"]["first_submit_us"]
        immediate = info["adaptive_immediate"]["first_submit_us"]
        if first_written is not None and immediate is not None:
            info["first_submit_shift_us"] = first_written - immediate
        print(path.name, json.dumps(info, ensure_ascii=False, indent=2))
