"""Exercise explicit HEVC capability with absent, AAC-only, and dual DLLs."""
import argparse
import shutil
import tempfile
from pathlib import Path
from types import SimpleNamespace

from run import build, private_run

LIBRARY = "hu-avcodec-aac.dll"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--aac", type=Path, required=True, help="trusted AAC-only DLL")
    parser.add_argument("--both", type=Path, required=True, help="trusted --hevc DLL")
    args = parser.parse_args()
    binary = build(args)
    for module in [None, args.aac, args.both]:
        with tempfile.TemporaryDirectory(prefix="hu-hevc-route-") as directory:
            work = Path(directory)
            program = work / "probe.exe"
            shutil.copyfile(binary, program)
            if module:
                shutil.copyfile(module, work / LIBRARY)
            options = SimpleNamespace(mode="auto", adapter="", hevc=module == args.both,
                                      apple=False, ordered=False)
            private_run(str(program), work, options, test="playback::backend::private_hevc_route")


if __name__ == "__main__":
    main()
