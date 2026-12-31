"""Private, synthetic 4K backlogged decoder A/B. Never connect a session."""

import argparse
import os
import re
import shutil
import statistics
import tempfile
from pathlib import Path
from unittest.mock import patch

from run import build, fixture, private_run

TEST = "playback::pressure::tests::private_compressed_backlog"


def measure(binary, work, args, *, active, readback):
    switches = {
        "HU_QA_AVC_SOFTWARE": "1" if args.mode == "software" else "0",
        "HU_QA_VIDEO_CATCH_UP": "1" if active else "0",
        "HU_QA_PRESSURE_READBACK": "1" if readback else "0",
    }
    with patch.dict(os.environ, switches):
        private_run(binary, work, args, test=TEST)
    log = (work / "result.log").read_text(encoding="utf-8", errors="replace")
    result = re.search(
        r"backend=(\S+) active=(true|false) outputs=68 checked=(\d+) "
        r"retired=(\d+) committed=(\d+) target_us=(\d+)", log
    )
    if result is None:
        raise RuntimeError("Missing pressure test result")
    backend, enabled, checked, retired, committed, elapsed = result.groups()
    actual = (enabled == "true", int(checked), int(retired), int(committed))
    expected = (active, (20 if active else 68) if readback else 0,
                48 if active else 0, 5 if active else 17)
    if actual != expected:
        raise RuntimeError(f"Unexpected {backend} counters {actual}, expected {expected}")
    return int(elapsed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--mode", choices=("nvdec", "hardware", "software", "hevc-cpu"),
                        required=True)
    parser.add_argument("--hevc", action="store_true", help="Use 4:4:4 HEVC instead of AVC")
    parser.add_argument("--target-dir", type=Path)
    parser.add_argument("--dll", type=Path, help="Optional HEVC sidecar, for hevc-cpu only")
    parser.add_argument("--rounds", type=int, choices=range(5), default=0,
                        help="Additional A B B A runs without pixel readback")
    parser.set_defaults(adapter="", apple=False, ordered=False)
    args = parser.parse_args()
    if args.hevc and args.mode not in {"nvdec", "hevc-cpu"}:
        parser.error("HEVC requires nvdec or hevc-cpu")
    if args.mode == "hevc-cpu":
        if not (args.hevc and args.dll and args.dll.is_file()):
            parser.error("hevc-cpu requires --hevc and --dll")
    elif args.dll is not None:
        parser.error("--dll is only valid with hevc-cpu")
    binary = build(args)
    with tempfile.TemporaryDirectory(prefix="hu-avc-pressure-") as tmp:
        work = Path(tmp)
        if args.mode == "hevc-cpu":
            shutil.copyfile(binary, work / "test.exe")
            shutil.copyfile(args.dll, work / "hu-avcodec-aac.dll")
            binary = str(work / "test.exe")
        fixture(work, "uhd", 3840, 544, 4, 2160, 17, True,
                verify=True, hevc=args.hevc, split=True)
        for active in (False, True):
            measure(binary, work, args, active=active, readback=True)
        # Exclude GPU readback and oracle I/O from timing. Report submitted
        # desktops separately. This is one burst, not a steady-state FPS test.
        timings = {False: [], True: []}
        for active in (False, True, True, False) * args.rounds:
            elapsed = measure(binary, work, args, active=active, readback=False)
            timings[active].append(elapsed)
        for active, samples in timings.items():
            if samples:
                print(f"{args.mode} hevc={args.hevc} active={active} "
                      f"committed={5 if active else 17}/17 target_us={samples} "
                      f"median_us={statistics.median(samples)}")


if __name__ == "__main__":
    main()
