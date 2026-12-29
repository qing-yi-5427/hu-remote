"""Run a deliberately muted, synthetic Windows rate test through the app worker.

Use a freshly built QA test binary and the isolated native AAC sidecar.
No networking, settings edits, real media, startup task or endpoint selection.
"""
import argparse
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

import water
from rate_audit import inspect
from run import NAME, PREFIX


def run(binary, dll, output, *, trim=False):
    output = output.resolve()
    if os.name != "nt" or os.environ.get("HU_QA_CLOCK_PROBE") != "1":
        raise ValueError("requires an explicit Windows HU_QA_CLOCK_PROBE=1")
    if not binary.is_file() or not dll.is_file():
        raise FileNotFoundError("missing test binary or native AAC library")
    output.mkdir(exist_ok=False, parents=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith("HU_QA_")}
    env.update(HU_QA_CLOCK_PROBE="1", HU_QA_AUDIO_DRIFT="1", HU_QA_AUDIO_WATER="1",
               HU_QA_AUDIO_TIMING="1", HU_QA_NATIVE_OUTPUT=str(output))
    if trim:
        del env["HU_QA_AUDIO_DRIFT"]
        env["HU_QA_AUDIO_TRIM"] = "1"
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        exe = Path(tmp) / "audio-test.exe"
        shutil.copyfile(binary, exe)
        shutil.copyfile(dll, Path(tmp) / NAME)
        name = PREFIX + "tests::muted_rate_ledger"
        if name not in subprocess.check_output([exe, "--list"], env=env, cwd=tmp).decode():
            raise ValueError("QA test not included in binary")
        subprocess.run([exe, name, "--ignored", "--exact", "--nocapture", "--test-threads=1"],
                       env=env, cwd=tmp, timeout=133, check=True)
    journal = output / "continuity-0.json"
    validation = water.analyze(journal)
    if validation["validation"] == "shape_only_interrupted":
        raise ValueError("interrupted playback or unverified terminal ledger")
    if trim:
        checked = json.loads(journal.read_text(encoding="utf-8"))["terminal"]["trim"]
        if checked["active_frames"] < 24 * 48000 or checked["extra"] == 0:
            raise ValueError("insufficient corrected output")
        print(json.dumps({"water": validation, "trim": checked}, indent=2))
        return
    checked = inspect(json.loads(journal.read_text(encoding="utf-8")))
    if checked["authorized_after_last_observation"]:
        raise ValueError("terminal observation did not include every access unit")
    if checked["active_mixer_s"] < 24:
        raise ValueError("less than one completed dwell")
    print(json.dumps({"water": validation, "rate": checked}, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--dll", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path, help="new private test folder")
    parser.add_argument("--trim", action="store_true", help="test the application resampler")
    args = parser.parse_args()
    run(args.binary, args.dll, args.output, trim=args.trim)
