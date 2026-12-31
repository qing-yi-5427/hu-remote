"""Independent checks of Windows Audio journal clocks.

A fixed-size CSV prefix allows exact reproduction of short runs. Never infer
the rest of a longer run by extending that prefix. The aggregate is useful
only if its coverage and continuity counters agree.
"""
import math
import statistics

STEP_US = 100
CLIP_US = 1_000_000
SLOPES = ("input_ppm", "endpoint_ppm", "queue_ppm", "skew_ppm")
RANKS = (50, 95, 99)


def fit(data, continuous):
    if not continuous or len(data) < 60 or data[-1][0] - data[0][0] < 60_000_000:
        return None
    # Use the two-pass standard-library fit as an independent check against
    # the online, centered sums in native_audio/trend.rs.
    times, values = zip(*data, strict=True)
    return statistics.linear_regression(times, values).slope * 1e6


def reduce_rows(rows, continuous):
    """Compute the expected complete-record values, independent of the journal."""
    audio = [r for r in rows if r["kind"] == "A"]
    events = [r for r in rows if r["kind"] == "R" and r["clock_us"] and r["position"]]
    video = [r for r in rows if r["kind"] == "V"]
    paired = [(r["at_us"], r["skew_us"]) for r in video if r["sr"] and r["skew_us"] is not None]
    values = [skew for _, skew in paired]
    outside = sum(abs(skew) > CLIP_US for skew in values)

    def ranks(absolute):
        # Round half away from zero. Python's round() has different ties.
        if outside or not values:
            return [None] * len(RANKS)
        ordered = sorted(
            (1 if absolute or skew >= 0 else -1)
            * ((abs(skew) + STEP_US // 2) // STEP_US) * STEP_US
            for skew in values
        )
        return [ordered[(len(ordered) * q - 1) // 100] for q in RANKS]

    arrivals = [(r["reference_us"], n * 10_000 - r["reference_us"]) for n, r in enumerate(audio)]
    endpoint = [(r["clock_us"], r["position"] * 1_000_000 / 48_000 - r["clock_us"])
                for r in events]
    queue = [(r["at_us"], r["queued"] * 1_000_000 / 48_000) for r in events]
    return {
        "single_revision": len({r["revision"] for r in rows}) <= 1,
        "mapped_audio": sum(r["sr"] for r in audio),
        "video_observations": len(video),
        "mapped_video": sum(r["sr"] for r in video),
        "valid_video_skews": len(paired),
        "skew_histogram_step_us": STEP_US,
        "skew_outside_histogram": outside,
        "skew_signed_us": ranks(False),
        "skew_abs_us": ranks(True),
        "max_abs_skew_us": max(map(abs, values), default=None),
        "input_ppm": fit(arrivals, continuous),
        "endpoint_ppm": fit(endpoint, continuous),
        "queue_ppm": fit(queue, continuous),
        "skew_ppm": fit(paired, continuous),
    }


def _check_counts(session, c, prefix):
    counts = ("mapped_audio", "video_observations", "mapped_video",
              "valid_video_skews", "skew_outside_histogram")
    if any(type(c[key]) is not int or c[key] < prefix[key] for key in counts):
        raise ValueError("clock count smaller than prefix")
    if (not c["mapped_audio"] <= session["authorized_audio"]
            or not c["skew_outside_histogram"] <= c["valid_video_skews"] <= c["mapped_video"]
            <= c["video_observations"] <= session["rows"] - session["authorized_audio"] - session["device_events"]):
        raise ValueError("invalid sender report coverage")
    if c["single_revision"] and not prefix["single_revision"]:
        raise ValueError("multiple revisions in prefix")
    maximum = c["max_abs_skew_us"]
    if c["valid_video_skews"]:
        if (type(maximum) is not int or maximum < (prefix["max_abs_skew_us"] or 0)
                or bool(c["skew_outside_histogram"]) != (maximum > CLIP_US)):
            raise ValueError("invalid maximum skew")
    elif maximum is not None:
        raise ValueError("maximum without a correlated video frame")
    if c["skew_histogram_step_us"] != STEP_US:
        raise ValueError("incompatible histogram resolution")
    for key, low in [("skew_signed_us", -CLIP_US), ("skew_abs_us", 0)]:
        values = c[key]
        if not c["valid_video_skews"] or c["skew_outside_histogram"]:
            if values != [None] * len(RANKS):
                raise ValueError("unavailable skew ranks must be null")
        elif (len(values) != len(RANKS)
              or any(type(x) is not int or x % STEP_US or not low <= x <= CLIP_US
                     or abs(x) > maximum + STEP_US // 2 for x in values)
              or sorted(values) != values):
            raise ValueError("invalid skew ranks")


def verify(session, rows):
    c = session["clocks"]
    if type(c["single_revision"]) is not bool or type(c["continuous"]) is not bool:
        raise ValueError("invalid clock continuity flags")
    continuous = (session["complete"] and c["single_revision"] and session["starts"] == 1
                  and not any(session[k] for k in ["lost", "interrupted_samples_after_start",
                                                   "underflows", "zero_padding_events"]))
    if c["continuous"] != continuous:
        raise ValueError("clock continuity conflicts with device counters")
    complete = session["rows"] == len(rows)
    prefix = reduce_rows(rows, continuous and complete)
    _check_counts(session, c, prefix)
    audio = [r for r in rows if r["kind"] == "A"]
    ticks = [r for r in rows if r["kind"] in ("R", "T", "D")]
    expected_counts = {
        "lost": sum(row["lost"] for row in audio),
        "starts": sum(row["decoder_us"] is not None for row in ticks),
        "underflows": max((row["underflows"] for row in ticks), default=0),
    }
    for key, expected in expected_counts.items():
        if (session[key] < expected or (complete and session[key] != expected)):
            raise ValueError(f"{key} conflicts with prefix")
    for key in SLOPES:
        value = c[key]
        if value is not None and (not continuous or type(value) not in (int, float)
                                  or not math.isfinite(value)):
            raise ValueError(f"unavailable or invalid {key}")
    if complete:
        for key, expected in prefix.items():
            got = c[key]
            if (key in SLOPES and expected is not None and got is not None
                    and math.isclose(got, expected, rel_tol=1e-10, abs_tol=0.000001)):
                continue
            if got != expected:
                raise ValueError(f"{key} disagrees with complete CSV")
    return "full_csv" if complete else "aggregate_and_prefix_counts"
