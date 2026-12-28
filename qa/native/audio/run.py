"""Run Windows audio QA. Only muted silent media reaches the device."""
import argparse
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
NAME = "hu-avcodec-aac.dll"
PREFIX = "native_audio::"


def test_binary(args):
    command = [
        "cargo", "test", "--locked", "-p", "ard-desktop", "--bin", "hu-remote",
        "--no-run", "--message-format=json",
    ]
    if args.no_default_features:
        command.append("--no-default-features")
    if args.release:
        command.append("--release")
    if args.target_dir:
        command.extend(["--target-dir", str(args.target_dir.resolve())])
    if args.features:
        command.extend(["--features", args.features])
    binary = None
    with subprocess.Popen(command, cwd=ROOT, stdout=subprocess.PIPE) as process:
        for line in process.stdout:
            message = json.loads(line)
            if message["reason"] == "compiler-message" and message["message"]["level"] == "error":
                print(message["message"]["rendered"])
            if (message["reason"] == "compiler-artifact" and
                    message["target"]["name"] == "hu-remote" and message.get("executable")):
                binary = Path(message["executable"])
    if process.returncode or binary is None:
        raise SystemExit("ard-desktop test binary could not be built")
    return binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dll", type=Path, required=True, help="DLL built with tools/build_native_audio.py")
    parser.add_argument("--target-dir", type=Path)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--no-default-features", action="store_true")
    parser.add_argument("--features")
    parser.add_argument("--decoder-only", action="store_true",
                        help="compare both PCM fixtures offline, without opening an endpoint")
    args = parser.parse_args()
    if not args.dll.is_file():
        parser.error(f"missing DLL at {args.dll}")
    subprocess.run(["node", HERE / "reference.mjs"], cwd=ROOT, check=True)
    binary = test_binary(args)
    with tempfile.TemporaryDirectory(prefix="hu-audio-test-") as temp:
        work = Path(temp)
        exe = work / "test.exe"
        shutil.copyfile(binary, exe)
        cwd = work / "cwd"
        cwd.mkdir()
        shutil.copyfile(args.dll, cwd / NAME)
        subprocess.run(["node", HERE / "spectral.mjs", work / "spectral.bin"], cwd=ROOT, check=True)
        head = [exe, "--nocapture", "--test-threads=1"]
        listing = subprocess.check_output([exe, "--list"], cwd=cwd).decode()
        decoders = PREFIX + "tests::native_decoder_"
        if listing.count(decoders) != 2 or PREFIX + "device::tests::" not in listing:
            raise SystemExit("native audio tests missing from binary")
        # A DLL only in the current directory must not be used.
        subprocess.run([*head, "--ignored", "--exact", PREFIX + "tests::does_not_search_current_working_directory"],
                       cwd=cwd, check=True)
        shutil.copyfile(args.dll, work / NAME)
        if args.decoder_only:
            subprocess.run([*head, "--ignored", decoders], cwd=cwd, check=True)
            return
        filters = [
            "--skip", "does_not_search_current_working_directory",
            "--skip", "clock_probe::", "--skip", "muted_rate_ledger",
        ]
        if os.environ.get("HU_QA_AUDIO_DEFER") != "1":
            filters.extend(["--skip", "muted_wasapi_late_packet_then_expiry"])
        elif "muted_wasapi_late_packet_then_expiry" not in listing:
            raise SystemExit("HU_QA_AUDIO_DEFER requires --features qa")
        subprocess.run([*head, "--include-ignored", *filters, PREFIX], cwd=cwd, check=True)


if __name__ == "__main__":
    main()
