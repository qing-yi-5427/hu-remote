"""Run the DirectComposition pointer test on a private desktop without screen capture."""

from argparse import Namespace
from pathlib import Path
from tempfile import TemporaryDirectory

from avc.run import build, private_run

TEST = "hevc::gpu::pointer::tests::clipped_pointer_uses_one_bitmap_without_representing_the_video"


def main():
    args = Namespace(
        target_dir=None,
        release=False,
        mode="hardware",
        adapter="",
        hevc=False,
        apple=False,
        ordered=False,
    )
    exe = build(args)
    with TemporaryDirectory(prefix="hu-pointer-") as directory:
        private_run(exe, Path(directory), args, test=TEST)


if __name__ == "__main__":
    main()
