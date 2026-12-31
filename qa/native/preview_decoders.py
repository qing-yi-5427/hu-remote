"""Corroborate the decoder expected for each packaged Windows video case.

Use module snapshots and VideoDecode counters from the child job only. They
cannot demonstrate a particular surface, color conversion or visible frame.
"""

import math

# Keep these independent of feature detection in the application. For example,
# four-stripe AVC with the optional NVIDIA path switched off should still use
# the Windows video decoder. Single-stripe AVC does not request NVDEC.
EXPECTED = {
    "avc-1080p": "mf-h264",
    "avc-4k": "nvdec",
    "avc-4k-driver-off": "mf-h264",
    "avc-4k-virtual": "nvdec",
    "hevc-4k": "nvdec",
    "hevc-4k-driver-off": "hevc-compatibility",
}


def number(value):
    return type(value) in (float, int) and 0 <= value < math.inf


def assess(case, rows, runtime):
    """Return counters and errors for the central part of one eight-second trial."""
    expected = EXPECTED[case]
    report = {
        "expected": expected,
        "samples": 0,
        "mf_h264": 0,
        "nvdec": 0,
        "video_decode_active": 0,
    }
    if not isinstance(rows, list) or not rows or len(rows) != runtime.get("samples"):
        return report, ["resource count disagrees with module snapshots"]
    errors = []
    previous = 0
    times = []
    levels = []
    observed = {"web_runtime": 0, "nvdec": 0, "native_aac": 0}
    for row in rows:
        if not isinstance(row, dict):
            return report, ["invalid process sample"]
        elapsed = row.get("elapsed_s")
        if not number(elapsed) or elapsed <= previous:
            return report, ["missing or non-monotonic elapsed time"]
        previous = elapsed
        for key in observed:
            observed[key] += row.get(key) == 1
        # Initial probes and destruction are included in the aggregate but
        # not in the active decoder check. Require positive process coverage.
        if not 2.0 <= elapsed <= 7.5:
            continue
        level = row.get("gpu_VideoDecode_pct")
        if (
            not number(level)
            or type(row.get("processes")) is not int
            or row["processes"] < 1
            or type(row.get("module_pids")) is not int
            or row["module_pids"] != row["processes"]
            or any(
                type(row.get(key)) is not int or row[key] not in (0, 1)
                for key in (*observed, "mf_h264")
            )
        ):
            errors.append("missing job video counter or decoder module observation")
            continue
        times.append(elapsed)
        levels.append(level)
        report["samples"] += 1
        report["mf_h264"] += row["mf_h264"]
        report["nvdec"] += row["nvdec"]
        report["video_decode_active"] += int(level > 0)
        if row["web_runtime"] or not row["native_aac"]:
            errors.append("unexpected modules during playback")
        if row["nvdec"] != int(expected == "nvdec"):
            errors.append("NVDEC observation disagrees with the assigned stream")
        if expected == "mf-h264" and not row["mf_h264"]:
            errors.append("Microsoft H.264 decoder module absent")
        if (level > 0) != (expected != "hevc-compatibility"):
            errors.append("process VideoDecode activity disagrees with the assigned stream")
    if any(runtime.get(key) != value for key, value in observed.items()):
        errors.append("job module counters disagree with the case report")
    if len(times) < 6 or times[-1] - times[0] < 3:
        errors.append("insufficient active decoder observations")
    if levels:
        report["video_decode_mean_pct"] = round(sum(levels) / len(levels), 4)
        report["coverage_seconds"] = round(times[-1] - times[0], 4)
    return report, list(dict.fromkeys(errors))
