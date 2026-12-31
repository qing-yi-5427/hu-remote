"""Compare an isolated Studio preview against v0.3.5's JS export field names.

The original panel runs under Node with a synthetic DOM and media counters,
without a real WebView. The native file is produced by the private UI driver.
"""

import json
import math
import subprocess
from datetime import datetime
from pathlib import Path


def reference():
    path = Path(__file__).with_name("diagnostics-reference.mjs")
    return json.loads(
        subprocess.check_output(
            ["node", "--experimental-vm-modules", "--no-warnings", str(path)], timeout=15
        )
    )


def missing(expected, actual, prefix=""):
    errors = []
    if isinstance(expected, dict):
        if not isinstance(actual, dict):
            return [prefix + " is not an object"]
        for key, child in expected.items():
            if key not in actual:
                errors.append(prefix + key + " is missing")
            else:
                errors.extend(missing(child, actual[key], prefix + key + "."))
    if isinstance(expected, list):
        if not isinstance(actual, list) or len(actual) < len(expected):
            errors.append(prefix + "incomplete array")
        elif expected:
            for i, item in enumerate(actual):
                errors.extend(missing(expected[0], item, f"{prefix}{i}."))
    return errors


def inspect_data(data, baseline, mode):
    hp = mode in ("h264", "hevc")
    errors = missing(baseline["hp" if hp else "standard"], data)
    if errors:
        return errors
    encoded = json.dumps(data, ensure_ascii=False).lower()
    if any(
        token in encoded
        for token in (
            "fixture",
            "window qa",
            "127.0.0.1",
            "localhost",
            "password",
            "clipboard",
            "username",
            "ssrc",
            "avatar",
            "address",
            "hostname",
            "peer",
            "inputsource",
            "filename",
            "filepath",
            "estimated_video_skew",
            "estimatedvideoskew",
        )
    ):
        errors.append("session report contains unexpected identifying or experimental fields")
    if (
        data["product"] != "互"
        or data["connected"] is not True
        or data["encrypted"] is not True
        or data["viewOnly"] != hp
        or data["awake"] != "off"
        or data["desktop"] != ([3840, 2160] if hp else [960, 600])
        or not data["time"].endswith("Z")
        or not datetime.fromisoformat(data["time"]).tzinfo
    ):
        errors.append("incorrect session details")
    if not hp:
        if (
            data["video"] != "inactive"
            or data["media"] != [0, 0]
            or not data["rfb"]["decodedUpdates"]
        ):
            errors.append("incorrect standard session")
        return errors
    if (
        data["codec"] != mode
        or data["quality"] != "highperf"
        or data["renderer"] != "D3D11"
        or data["media"] != [3840, 2160]
        or data["stripes"] != 4
        or data["video"] != "streaming"
        or not data["decodedStripes"]
        or not data["commits"]
        or data["paintedRefreshes"] is not None
        or data["droppedStripes"] is not None
    ):
        errors.append("incorrect video report")
    pipe = data["pipeline"]
    if not all(
        isinstance(pipe[k], int) and pipe[k] > 0
        for k in ("ms", "packets", "assembled", "decoded", "commits")
    ):
        errors.append("missing pipeline activity")
    intervals = [data[f"commitIntervalP{n}Ms"] for n in (50, 95, 99)]
    if not all(x > 0 and math.isfinite(x) for x in intervals) or intervals != sorted(intervals):
        errors.append("invalid percentiles")
    net = data["network"]
    if [v["index"] for v in net["video"]] != [0, 1, 2, 3]:
        errors.append("missing network stripes")
    for row in (net["audio"], *net["video"]):
        if not row["received"] or row["lost"] or row["missing"] or row["jitterMs"] < 0:
            errors.append("incomplete network report")
    if not data["audio"]["decodedFrames"] or data["audio"]["playback"]["skewMs"] is None:
        errors.append("missing audio clock")
    return errors


def inspect_report(path, mode):
    try:
        ui = json.loads((path / "window.json").read_bytes())["chrome"]
        if not ui["done"] or not any(
            r["name"] == "diagnostics" and r["ok"] and r["diagnostics"] for r in ui["samples"]
        ):
            return ["did not exercise diagnostics panel"]
        return inspect_data(json.loads((path / "session.json").read_bytes()), reference(), mode)
    except (OSError, subprocess.SubprocessError, KeyError, TypeError, ValueError, AttributeError):
        return ["unreadable diagnostics or reference export"]
